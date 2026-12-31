//! A Word document (.docx) of some pages (B3-02, ADR 0041, #877,
//! docs/architecture/docx-export.md): their text, in the order MuPDF reads it, as paragraphs
//! whose runs keep the font family, size, weight, slant, colour, underline and strike-through,
//! and their pictures. When `keep_layout` is true, paragraphs (alignment, indents, spacing,
//! horizontal divider rules), tables (bordered and borderless), columns, headers and footers, lists,
//! pictures with text beside them and vertical writing are reconstructed as native Word elements on
//! a best-effort basis, falling back to plain paragraphs when uncertain or over
//! limits; when `keep_layout` is false, plain paragraphs and inline pictures are emitted as
//! before.
//!
//! MuPDF has a writer of its own for this, but the binding gives it a file name to write to and
//! the worker has none by design (ADR 0008): it writes to the handle it is given. So the document
//! is made here, from the structured text and drawings MuPDF extracts, and nothing of it comes
//! from outside: no template, no metadata, no author and no date.

mod hf;
mod layout;
mod list;

use std::fmt::Write as _;
use std::io::Write;

use mupdf::text_page::TextBlockType;
use mupdf::{ImageFormat, Page, TextBlock, TextChar, TextCharFlags, TextPageFlags};

use super::{EngineError, PdfDocument};
use crate::zip::Archive;

/// The most the document may take once written, in bytes: what the worker holds in memory for it
/// is a little more than twice this.
pub const MAX_DOCX_BYTES: usize = 192 * 1024 * 1024;

/// The most pictures a document keeps, and the most bytes of them: the rest are left out.
const MAX_PICTURES: usize = 2_000;
const MAX_PICTURE_BYTES: usize = 64 * 1024 * 1024;
/// A picture of more pixels than this is left out: its PNG would be too large to be of use.
const MAX_PICTURE_PIXELS: u64 = 25_000_000;

/// How wide, at most, a margin is: an inch, as Word's own.
const MAX_MARGIN_PT: f32 = 72.0;

/// The margin of a page of `width` by `height` points: a tenth of its short side, between a quarter
/// of an inch and an inch, so that a small page keeps room for its text.
fn margin(width: f32, height: f32) -> f32 {
    (width.min(height) * 0.1).clamp(18.0, MAX_MARGIN_PT)
}
/// The largest size of a letter Word has: 819 points, in half points.
const MAX_HALF_POINTS: u32 = 1_638;

const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";
const NAMESPACES: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\" \
xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\"";

const CONTENT_TYPES: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Default Extension=\"png\" ContentType=\"image/png\"/>\
<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
<Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/>\
</Types>";

const ROOT_RELATIONSHIPS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
</Relationships>";

/// What a paragraph and a letter are when nothing says otherwise: Calibri for Latin letters and
/// Microsoft JhengHei for Chinese ones, 11 points, a little room below each paragraph.
const STYLES: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
<w:docDefaults>\
<w:rPrDefault><w:rPr>\
<w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Microsoft JhengHei\" w:cs=\"Calibri\"/>\
<w:sz w:val=\"22\"/><w:szCs w:val=\"22\"/>\
<w:lang w:val=\"en-US\" w:eastAsia=\"zh-TW\" w:bidi=\"ar-SA\"/>\
</w:rPr></w:rPrDefault>\
<w:pPrDefault><w:pPr><w:spacing w:after=\"120\" w:line=\"259\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault>\
</w:docDefaults>\
<w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/><w:qFormat/></w:style>\
</w:styles>";

/// How Word lays the document out: by the rules of Word 2013 and later (mode 15). Without this part
/// Word takes the document for one of Word 2007 (mode 12) and opens it in its compatibility mode
/// (#947). Nothing else is in it: no revision numbers (`w:rsids`), no names, no references.
const SETTINGS: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:settings xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
<w:compat>\
<w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/>\
</w:compat>\
</w:settings>";

/// The family of fonts Word is told to draw a run in: one of four that every Windows computer
/// has, by what MuPDF says the font is. The font's name is not read: a PDF's fonts are mostly
/// subsets named for the program that made them, which the reader's computer does not have, and
/// the binding's accessor for the name panics on one that is not UTF-8 (found by fuzzing).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Family {
    Sans,
    Serif,
    Mono,
    /// The private-use letters of a symbol font (a bullet, an arrow) mean what they mean in Symbol.
    Symbol,
    /// Those that are bullets of Word's own lists and other signs in Symbol: only for the bullet of
    /// a list, see `list.rs`.
    Wingdings,
}

impl Family {
    fn name(self) -> &'static str {
        match self {
            Family::Sans => "Arial",
            Family::Serif => "Times New Roman",
            Family::Mono => "Courier New",
            Family::Symbol => "Symbol",
            Family::Wingdings => "Wingdings",
        }
    }
}

/// How a run of letters looks.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Style {
    family: Family,
    half_points: u32,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    /// 0xRRGGBB.
    color: u32,
}

impl Style {
    /// The look of the letter `c`, which is `ch`.
    fn of(ch: &TextChar, c: char) -> Self {
        let flags = ch.flags();
        let (bold, italic, family) = match ch.font() {
            Some(font) => (
                font.is_bold(),
                font.is_italic(),
                if font.is_monospaced() {
                    Family::Mono
                } else if font.is_serif() {
                    Family::Serif
                } else {
                    Family::Sans
                },
            ),
            None => (false, false, Family::Sans),
        };
        let half_points = (ch.size() * 2.0).round();
        let half_points = if half_points.is_finite() {
            (half_points as i64).clamp(2, i64::from(MAX_HALF_POINTS)) as u32
        } else {
            22
        };
        Self {
            family: if ('\u{F020}'..='\u{F0FF}').contains(&c) {
                Family::Symbol
            } else {
                family
            },
            half_points,
            bold: bold || flags.contains(TextCharFlags::BOLD),
            italic,
            underline: flags.contains(TextCharFlags::UNDERLINE),
            strike: flags.contains(TextCharFlags::STRIKEOUT),
            color: ch.argb() & 0x00FF_FFFF,
        }
    }
}

/// Whether `c` is written into the document: the letters of a page, but not what is invisible,
/// or controls, or what XML cannot hold, or what turns the order of what follows around.
fn is_kept(c: char) -> bool {
    !(c.is_control()
        || matches!(
            c,
            '\u{00AD}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{206F}'
                | '\u{FEFF}'
                | '\u{FFFE}'
                | '\u{FFFF}'
        ))
}

/// Whether `c` is written without a space between it and the next one: Chinese, Japanese and
/// Korean text has none between words.
fn is_wide(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' | '\u{F900}'..='\u{FAFF}'
        | '\u{FE30}'..='\u{FE4F}' | '\u{FF00}'..='\u{FFEF}' | '\u{20000}'..='\u{3FFFF}')
}

/// Whether two lines of a paragraph, the one ending in `last` and the next starting with `next`,
/// are joined with a space: not where there is one already, nor between Chinese letters, nor
/// after the hyphen that breaks a word across two lines (the hyphen stays: a compound word has
/// one, and a reader sees through the other).
pub(super) fn space_between(last: char, next: char) -> bool {
    !(last.is_whitespace()
        || next.is_whitespace()
        || is_wide(last)
        || is_wide(next)
        || (last == '-' && next.is_lowercase()))
}

fn escape(text: &str, into: &mut String) {
    for c in text.chars() {
        match c {
            '&' => into.push_str("&amp;"),
            '<' => into.push_str("&lt;"),
            '>' => into.push_str("&gt;"),
            '"' => into.push_str("&quot;"),
            c => into.push(c),
        }
    }
}

fn write_run_rpr(style: Style, xml: &mut String) {
    xml.push_str("<w:rPr>");
    // In the order the schema asks for: fonts, weight, slant, strike, colour, size, underline.
    let family = style.family.name();
    let _ = write!(
        xml,
        "<w:rFonts w:ascii=\"{family}\" w:hAnsi=\"{family}\" w:cs=\"{family}\"/>"
    );
    if style.bold {
        xml.push_str("<w:b/><w:bCs/>");
    }
    if style.italic {
        xml.push_str("<w:i/><w:iCs/>");
    }
    if style.strike {
        xml.push_str("<w:strike/>");
    }
    if style.color != 0 {
        let _ = write!(xml, "<w:color w:val=\"{:06X}\"/>", style.color);
    }
    let _ = write!(
        xml,
        "<w:sz w:val=\"{0}\"/><w:szCs w:val=\"{0}\"/>",
        style.half_points
    );
    if style.underline {
        xml.push_str("<w:u w:val=\"single\"/>");
    }
    xml.push_str("</w:rPr>");
}

fn write_run_xml(style: Style, text: &str, xml: &mut String) {
    xml.push_str("<w:r>");
    write_run_rpr(style, xml);
    xml.push_str("<w:t xml:space=\"preserve\">");
    escape(text, xml);
    xml.push_str("</w:t></w:r>");
}

/// A paragraph of text: the XML of its runs, or nothing if it has no letter that shows.
fn text_paragraph(block: &TextBlock) -> Option<String> {
    let mut runs: Vec<(Style, String)> = Vec::new();
    let mut last: Option<char> = None;
    for (number, line) in block.lines().enumerate() {
        let mut first_of_line = true;
        for ch in line.chars() {
            let Some(c) = ch.char().filter(|c| is_kept(*c)) else {
                continue;
            };
            let style = Style::of(&ch, c);
            // Another line of the paragraph: a space, unless there is one already or Chinese.
            if first_of_line
                && number > 0
                && last.is_some_and(|last| space_between(last, c))
                && let Some((_, text)) = runs.last_mut()
            {
                text.push(' ');
            }
            first_of_line = false;
            match runs.last_mut() {
                Some((have, text)) if *have == style => text.push(c),
                _ => runs.push((style, c.to_string())),
            }
            last = Some(c);
        }
    }
    if runs.iter().all(|(_, text)| text.trim().is_empty()) {
        return None;
    }
    // No spaces at either end of the paragraph.
    if let Some((_, text)) = runs.first_mut() {
        *text = text.trim_start().to_owned();
    }
    if let Some((_, text)) = runs.last_mut() {
        *text = text.trim_end().to_owned();
    }
    let mut xml = String::new();
    for (style, text) in runs.iter().filter(|(_, text)| !text.is_empty()) {
        write_run_xml(*style, text, &mut xml);
    }
    Some(xml)
}

/// The pictures kept so far, as PNG files.
#[derive(Default)]
struct Pictures {
    files: Vec<Vec<u8>>,
    bytes: usize,
}

/// A paragraph of one picture, `width` by `height` points at most as wide as `limit`: its XML, or
/// nothing if it is left out (too small, too large, too many, or not a picture MuPDF gives pixels).
fn picture_paragraph(
    block: &TextBlock,
    limit: f32,
    pictures: &mut Pictures,
    image_rid_base: usize,
) -> Option<String> {
    let bounds = block.bounds();
    let (mut width, mut height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
    if !(width.is_finite() && height.is_finite()) || width < 2.0 || height < 2.0 {
        return None;
    }
    if pictures.files.len() >= MAX_PICTURES {
        return None;
    }
    let image = block.image()?;
    if u64::from(image.width()) * u64::from(image.height()) > MAX_PICTURE_PIXELS {
        return None;
    }
    let pixmap = image.to_pixmap().ok()?;
    // PNG takes gray and RGB, with or without transparency.
    let color = pixmap.color_space()?;
    if !(color.is_gray() || color.is_rgb()) {
        return None;
    }
    let mut png = Vec::new();
    pixmap.write_to(&mut png, ImageFormat::PNG).ok()?;
    if pictures.bytes.saturating_add(png.len()) > MAX_PICTURE_BYTES {
        return None;
    }
    if width > limit {
        height *= limit / width;
        width = limit;
    }
    pictures.bytes += png.len();
    pictures.files.push(png);
    let number = pictures.files.len();
    let (cx, cy) = (emu(width), emu(height));
    Some(format!(
        "<w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
<wp:extent cx=\"{cx}\" cy=\"{cy}\"/><wp:docPr id=\"{number}\" name=\"Picture {number}\"/>\
<a:graphic><a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
<pic:pic><pic:nvPicPr><pic:cNvPr id=\"{number}\" name=\"image{number}.png\"/><pic:cNvPicPr/></pic:nvPicPr>\
<pic:blipFill><a:blip r:embed=\"rId{id}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
<pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm>\
<a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr></pic:pic>\
</a:graphicData></a:graphic></wp:inline></w:drawing></w:r>",
        id = image_rid_base + number
    ))
}

/// The longest side a picture may have (`ST_PositiveCoordinate`).
const MAX_SIDE_EMU: f64 = 27_273_042_316_900.0;

/// English Metric Units: what Word measures a picture in; 12,700 to the point.
fn emu(points: f32) -> i64 {
    (f64::from(points) * 12_700.0)
        .round()
        .clamp(1.0, MAX_SIDE_EMU) as i64
}

/// Twentieths of a point: what Word measures a page in.
fn twips(points: f32) -> i64 {
    (f64::from(points) * 20.0).round().clamp(240.0, 31_680.0) as i64
}

/// The properties of the section a page is, in the size the page has.
fn section(
    width: f32,
    height: f32,
    hdr_rid: Option<&str>,
    ftr_rid: Option<&str>,
    pg_num_start: Option<u32>,
) -> String {
    let (w, h, m) = (twips(width), twips(height), twips(margin(width, height)));
    let orientation = if width > height {
        " w:orient=\"landscape\""
    } else {
        ""
    };
    // OOXML CT_SectPr child order (matching `layout::render_sect_pr`):
    // headerReference, footerReference, pgSz, pgMar, pgNumType.
    let mut out = String::from("<w:sectPr>");
    if let Some(rid) = hdr_rid {
        let _ = write!(
            out,
            "<w:headerReference w:type=\"default\" r:id=\"{rid}\"/>"
        );
    }
    if let Some(rid) = ftr_rid {
        let _ = write!(
            out,
            "<w:footerReference w:type=\"default\" r:id=\"{rid}\"/>"
        );
    }
    let _ = write!(
        out,
        "<w:pgSz w:w=\"{w}\" w:h=\"{h}\"{orientation}/>\
<w:pgMar w:top=\"{m}\" w:right=\"{m}\" w:bottom=\"{m}\" w:left=\"{m}\" w:header=\"{m}\" w:footer=\"{m}\" w:gutter=\"0\"/>"
    );
    if let Some(start) = pg_num_start {
        let _ = write!(out, "<w:pgNumType w:start=\"{start}\"/>");
    }
    out.push_str("</w:sectPr>");
    out
}

/// A paragraph with `content`, which ends the section `section` if it is given.
fn paragraph(content: &str, section: Option<&str>) -> String {
    match section {
        Some(section) => format!("<w:p><w:pPr>{section}</w:pPr>{content}</w:p>"),
        None => format!("<w:p>{content}</w:p>"),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_page_plain(
    page: &Page,
    width: f32,
    height: f32,
    pictures: &mut Pictures,
    image_rid_base: usize,
    hdr_rid: Option<&str>,
    ftr_rid: Option<&str>,
    pg_num_start: Option<u32>,
    last_page: bool,
    body: &mut String,
) -> Result<(), EngineError> {
    let limit = (width - 2.0 * margin(width, height)).max(36.0);
    let text = page.to_text_page(TextPageFlags::PRESERVE_IMAGES)?;
    let mut contents: Vec<String> = Vec::new();
    let mut pending = 0usize;
    for block in text.blocks() {
        let found = match block.r#type() {
            TextBlockType::Text => text_paragraph(&block),
            TextBlockType::Image => picture_paragraph(&block, limit, pictures, image_rid_base),
            _ => None,
        };
        if let Some(found) = found {
            pending += found.len();
            contents.push(found);
        }
        if body.len() + pending > MAX_DOCX_BYTES {
            return Err(EngineError::OutputTooLarge);
        }
    }
    // The last paragraph of a page ends its section, so that the next page starts on a new
    // page and may be another size; the last page's section is the body's own.
    let ends = (!last_page).then(|| section(width, height, hdr_rid, ftr_rid, pg_num_start));
    match contents.pop() {
        Some(last) => {
            for content in &contents {
                body.push_str(&paragraph(content, None));
            }
            body.push_str(&paragraph(&last, ends.as_deref()));
        }
        // A page with nothing to say is an empty paragraph, which a section needs.
        None => body.push_str(&paragraph("", ends.as_deref())),
    }
    if last_page {
        body.push_str(&section(width, height, hdr_rid, ftr_rid, pg_num_start));
    }
    Ok(())
}

impl PdfDocument {
    /// Writes to `out` a Word document of `pages` (0-based, no repeats), in the order given: each
    /// page is a section of its own, the size the page has. When `keep_layout` is true, paragraphs
    /// (alignment, indents, spacing, horizontal divider rules), tables, multi-column sections, and
    /// repeating headers/footers with page numbers are reconstructed on a best-effort basis; when
    /// false, plain paragraphs and inline pictures are emitted as before.
    /// Returns the bytes written. The worker never writes a file but the one it is handed.
    pub fn docx(
        &self,
        pages: &[u32],
        keep_layout: bool,
        out: &mut impl Write,
    ) -> Result<u64, EngineError> {
        if pages.is_empty() {
            return Err(EngineError::InvalidEdit("no pages to export"));
        }
        let count = self.page_count()?;
        let mut seen = std::collections::HashSet::new();
        for &page in pages {
            if page >= count {
                return Err(EngineError::PageOutOfRange(page));
            }
            if !seen.insert(page) {
                return Err(EngineError::InvalidEdit("a page appears twice"));
            }
        }

        let mut hf_plan = if keep_layout {
            hf::analyze_headers_footers(self, pages, count)?
        } else {
            hf::HfPlan::empty(pages.len())
        };

        const BLANK_HDR_RID: &str = "rIdBlankHdr";
        const BLANK_FTR_RID: &str = "rIdBlankFtr";
        let mut seen_header = false;
        let mut seen_footer = false;
        let mut used_blank_hdr = false;
        let mut used_blank_ftr = false;

        let mut body = String::new();
        let mut pictures = Pictures::default();
        let mut numbering = list::Numbering::default();
        for (position, &index) in pages.iter().enumerate() {
            let page = self.load_page(index)?;
            let bounds = page.bounds()?;
            let (width, height) = (bounds.x1 - bounds.x0, bounds.y1 - bounds.y0);
            let (width, height) =
                if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
                    (width, height)
                } else {
                    (612.0, 792.0)
                };
            let last_page = position + 1 == pages.len();
            let dir = &hf_plan.pages[position];

            // Word inherits headers/footers from the previous section whenever `<w:headerReference>`
            // or `<w:footerReference>` is omitted. Attach a blank part whenever a section has no
            // header/footer after an earlier section had one.
            let mut need_blank_hdr = false;
            let hdr_rid = if let Some(idx) = dir.hdr_part {
                Some(hf_plan.parts[idx].rid.as_str())
            } else if seen_header {
                need_blank_hdr = true;
                Some(BLANK_HDR_RID)
            } else {
                None
            };
            let mut need_blank_ftr = false;
            let ftr_rid = if let Some(idx) = dir.ftr_part {
                Some(hf_plan.parts[idx].rid.as_str())
            } else if seen_footer {
                need_blank_ftr = true;
                Some(BLANK_FTR_RID)
            } else {
                None
            };

            let meta = layout::PageSectionMeta {
                hdr_rid,
                ftr_rid,
                pg_num_start: dir.pg_num_start,
                is_first_page: position == 0,
                is_last_page: last_page,
                image_rid_base: hf_plan.image_rid_base,
                strip_segs: &dir.strip_segs,
                strip_top_rule_y: dir.strip_top_rule_y,
                strip_bot_rule_y: dir.strip_bot_rule_y,
            };
            if keep_layout
                && let Some(rendered) = layout::render_page(
                    &page,
                    width,
                    height,
                    &mut pictures,
                    &mut numbering,
                    body.len(),
                    &meta,
                )?
            {
                if dir.hdr_part.is_some() {
                    seen_header = true;
                } else if need_blank_hdr {
                    used_blank_hdr = true;
                }
                if dir.ftr_part.is_some() {
                    seen_footer = true;
                } else if need_blank_ftr {
                    used_blank_ftr = true;
                }
                hf_plan.note_section(position, width, rendered.side_margins);
                body.push_str(&rendered.xml);
                if body.len() > MAX_DOCX_BYTES {
                    return Err(EngineError::OutputTooLarge);
                }
            } else {
                // Falling back to plain paragraphs keeps all text in body, so unlink any prior
                // header/footer to avoid duplicating it on this page.
                let plain_hdr = if seen_header {
                    used_blank_hdr = true;
                    Some(BLANK_HDR_RID)
                } else {
                    None
                };
                let plain_ftr = if seen_footer {
                    used_blank_ftr = true;
                    Some(BLANK_FTR_RID)
                } else {
                    None
                };
                let plain_pg_start = keep_layout.then_some(dir.pg_num_start).flatten();
                render_page_plain(
                    &page,
                    width,
                    height,
                    &mut pictures,
                    hf_plan.image_rid_base,
                    plain_hdr,
                    plain_ftr,
                    plain_pg_start,
                    last_page,
                    &mut body,
                )?;
            }
        }

        let mut document = String::with_capacity(body.len() + 1024);
        document.push_str(XML_HEADER);
        let _ = write!(document, "<w:document {NAMESPACES}><w:body>");
        document.push_str(&body);
        document.push_str("</w:body></w:document>");
        drop(body);

        let hdr_count = hf_plan
            .parts
            .iter()
            .filter(|p| p.kind == hf::HfKind::Header)
            .count();
        let ftr_count = hf_plan
            .parts
            .iter()
            .filter(|p| p.kind == hf::HfKind::Footer)
            .count();
        let blank_hdr_target = format!("header{}.xml", hdr_count + 1);
        let blank_ftr_target = format!("footer{}.xml", ftr_count + 1);

        let content_types_owned: Option<String> = if hf_plan.parts.is_empty()
            && !used_blank_hdr
            && !used_blank_ftr
            && numbering.is_empty()
        {
            None
        } else {
            let mut ct = String::from(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
<Default Extension=\"xml\" ContentType=\"application/xml\"/>\
<Default Extension=\"png\" ContentType=\"image/png\"/>\
<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
<Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/>",
            );
            for part in &hf_plan.parts {
                let mime = match part.kind {
                    hf::HfKind::Header => {
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"
                    }
                    hf::HfKind::Footer => {
                        "application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"
                    }
                };
                let _ = write!(
                    ct,
                    "<Override PartName=\"/word/{}\" ContentType=\"{mime}\"/>",
                    part.target
                );
            }
            if used_blank_hdr {
                let _ = write!(
                    ct,
                    "<Override PartName=\"/word/{blank_hdr_target}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/>"
                );
            }
            if used_blank_ftr {
                let _ = write!(
                    ct,
                    "<Override PartName=\"/word/{blank_ftr_target}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/>"
                );
            }
            if !numbering.is_empty() {
                ct.push_str(
                    "<Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/>",
                );
            }
            ct.push_str("</Types>");
            Some(ct)
        };

        let mut relationships = String::from(XML_HEADER);
        relationships.push_str(
            "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/>\
<Relationship Id=\"rIdSettings\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings\" Target=\"settings.xml\"/>",
        );
        for part in &hf_plan.parts {
            let rel_type = match part.kind {
                hf::HfKind::Header => {
                    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header"
                }
                hf::HfKind::Footer => {
                    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer"
                }
            };
            let _ = write!(
                relationships,
                "<Relationship Id=\"{}\" Type=\"{rel_type}\" Target=\"{}\"/>",
                part.rid, part.target
            );
        }
        if used_blank_hdr {
            let _ = write!(
                relationships,
                "<Relationship Id=\"{BLANK_HDR_RID}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/header\" Target=\"{blank_hdr_target}\"/>"
            );
        }
        if used_blank_ftr {
            let _ = write!(
                relationships,
                "<Relationship Id=\"{BLANK_FTR_RID}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer\" Target=\"{blank_ftr_target}\"/>"
            );
        }
        if !numbering.is_empty() {
            relationships.push_str(
                "<Relationship Id=\"rIdNumbering\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering\" Target=\"numbering.xml\"/>",
            );
        }
        for number in 1..=pictures.files.len() {
            let _ = write!(
                relationships,
                "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/image\" Target=\"media/image{number}.png\"/>",
                hf_plan.image_rid_base + number
            );
        }
        relationships.push_str("</Relationships>");

        let mut archive = Archive::new(MAX_DOCX_BYTES);
        let too_large = |_| EngineError::OutputTooLarge;
        let ct_bytes = content_types_owned
            .as_deref()
            .unwrap_or(CONTENT_TYPES)
            .as_bytes();
        archive
            .add("[Content_Types].xml", ct_bytes)
            .map_err(too_large)?;
        archive
            .add("_rels/.rels", ROOT_RELATIONSHIPS.as_bytes())
            .map_err(too_large)?;
        archive
            .add("word/document.xml", document.as_bytes())
            .map_err(too_large)?;
        drop(document);
        archive
            .add("word/styles.xml", STYLES.as_bytes())
            .map_err(too_large)?;
        archive
            .add("word/settings.xml", SETTINGS.as_bytes())
            .map_err(too_large)?;
        archive
            .add("word/_rels/document.xml.rels", relationships.as_bytes())
            .map_err(too_large)?;
        if !numbering.is_empty() {
            archive
                .add("word/numbering.xml", numbering.xml().as_bytes())
                .map_err(too_large)?;
        }
        for part in &hf_plan.parts {
            archive
                .add(&format!("word/{}", part.target), part.xml().as_bytes())
                .map_err(too_large)?;
        }
        if used_blank_hdr {
            let xml = hf::HfPlan::blank_header_xml();
            archive
                .add(&format!("word/{blank_hdr_target}"), xml.as_bytes())
                .map_err(too_large)?;
        }
        if used_blank_ftr {
            let xml = hf::HfPlan::blank_footer_xml();
            archive
                .add(&format!("word/{blank_ftr_target}"), xml.as_bytes())
                .map_err(too_large)?;
        }
        for (index, png) in pictures.files.iter().enumerate() {
            archive
                .add(&format!("word/media/image{}.png", index + 1), png)
                .map_err(too_large)?;
        }
        drop(pictures);
        let bytes = archive.finish().map_err(too_large)?;
        out.write_all(&bytes).map_err(EngineError::Write)?;
        Ok(bytes.len() as u64)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use mupdf::pdf::{InsertImageOptions, PageImageSource, PdfDocument as MuPdfDocument};
    use mupdf::{Colorspace, Pixmap, Rect};

    use super::*;
    use crate::zip;

    fn corpus(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// A PDF whose pages are `(width, height, content stream)`, with the four fonts F1 (Helvetica),
    /// F2 (Helvetica-Bold), F3 (Helvetica-Oblique) and F4 (Courier) to use in them.
    pub(in crate::engine) fn pdf_of(pages: &[(u32, u32, &str)]) -> Vec<u8> {
        let fonts = [
            "Helvetica",
            "Helvetica-Bold",
            "Helvetica-Oblique",
            "Courier",
        ]
        .map(|font| format!("<< /Type /Font /Subtype /Type1 /BaseFont /{font} >>"));
        pdf_with_fonts(&fonts, pages)
    }

    /// The same with the four fonts `fonts`, objects 3 to 6 of the file.
    fn pdf_with_fonts(fonts: &[String; 4], pages: &[(u32, u32, &str)]) -> Vec<u8> {
        let kids: Vec<String> = (0..pages.len())
            .map(|k| format!("{} 0 R", 7 + 2 * k))
            .collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {} >>",
                kids.join(" "),
                pages.len()
            ),
        ];
        objects.extend_from_slice(fonts);
        for (k, (width, height, content)) in pages.iter().enumerate() {
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents {} 0 R \
/Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R /F4 6 0 R >> >> >>",
                8 + 2 * k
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
        pdf
    }

    fn docx_of(pdf: &[u8], pages: &[u32]) -> Vec<u8> {
        docx_with_layout(pdf, pages, false)
    }

    fn docx_with_layout(pdf: &[u8], pages: &[u32], keep_layout: bool) -> Vec<u8> {
        let doc = PdfDocument::from_bytes(pdf).expect("open");
        let mut out = Vec::new();
        let written = doc.docx(pages, keep_layout, &mut out).expect("exported");
        assert_eq!(written, out.len() as u64);
        out
    }

    fn part(docx: &[u8], name: &str) -> String {
        let files = zip::read(docx);
        let (_, data) = files
            .iter()
            .find(|(file, _)| file == name)
            .unwrap_or_else(|| {
                panic!(
                    "{name} is not in {:?}",
                    files.iter().map(|file| &file.0).collect::<Vec<_>>()
                )
            });
        String::from_utf8(data.clone()).expect("UTF-8")
    }

    /// Checks that `xml` is well formed, as far as what is written here can go wrong: tags nest and
    /// close, attributes are quoted, and `<` and `&` mean what they should.
    fn assert_well_formed(xml: &str) {
        let bytes = xml.as_bytes();
        let mut stack: Vec<String> = Vec::new();
        let mut at = 0;
        let mut roots = 0;
        while at < bytes.len() {
            if xml[at..].starts_with("<?") {
                at += xml[at..].find("?>").expect("the declaration ends") + 2;
            } else if xml[at..].starts_with("</") {
                let end = at + xml[at..].find('>').expect("the closing tag ends");
                let name = &xml[at + 2..end];
                assert_eq!(stack.pop().as_deref(), Some(name), "at {at}");
                at = end + 1;
            } else if bytes[at] == b'<' {
                let mut end = at + 1;
                while !matches!(bytes[end], b' ' | b'/' | b'>') {
                    end += 1;
                }
                let name = xml[at + 1..end].to_owned();
                assert!(!name.is_empty() && !name.contains('<'), "at {at}");
                at = end;
                loop {
                    while bytes[at] == b' ' {
                        at += 1;
                    }
                    match bytes[at] {
                        b'>' => {
                            if stack.is_empty() {
                                roots += 1;
                            }
                            stack.push(name);
                            at += 1;
                            break;
                        }
                        b'/' => {
                            assert_eq!(bytes[at + 1], b'>', "at {at}");
                            if stack.is_empty() {
                                roots += 1;
                            }
                            at += 2;
                            break;
                        }
                        _ => {
                            let equals =
                                at + xml[at..].find('=').expect("an attribute has a value");
                            assert!(!xml[at..equals].contains(['<', '>', '"', ' ']), "at {at}");
                            assert_eq!(bytes[equals + 1], b'"', "at {at}");
                            let close =
                                equals + 2 + xml[equals + 2..].find('"').expect("the value ends");
                            let value = &xml[equals + 2..close];
                            assert!(!value.contains('<'), "{value}");
                            check_entities(value);
                            at = close + 1;
                        }
                    }
                }
            } else {
                let end = xml[at..].find('<').map_or(bytes.len(), |next| at + next);
                check_entities(&xml[at..end]);
                at = end;
            }
        }
        assert!(stack.is_empty(), "unclosed: {stack:?}");
        assert_eq!(roots, 1, "one root");
    }

    /// Every `&` starts one of the five entities.
    fn check_entities(text: &str) {
        let mut rest = text;
        while let Some(at) = rest.find('&') {
            let after = &rest[at..];
            assert!(
                ["&amp;", "&lt;", "&gt;", "&quot;", "&apos;"]
                    .iter()
                    .any(|entity| after.starts_with(entity)),
                "a stray & in {text:?}"
            );
            rest = &after[1..];
        }
    }

    /// The runs of a document: what their properties say, and their text.
    fn runs(xml: &str) -> Vec<(String, String)> {
        xml.split("<w:r>")
            .skip(1)
            .filter(|run| run.contains("<w:t "))
            .map(|run| {
                let properties = run.split("</w:rPr>").next().unwrap().to_owned();
                let text = run
                    .split("preserve\">")
                    .nth(1)
                    .unwrap()
                    .split("</w:t>")
                    .next()
                    .unwrap();
                (properties, text.to_owned())
            })
            .collect()
    }

    #[test]
    fn the_words_of_a_page_are_in_the_document_in_both_scripts() {
        let docx = docx_of(&corpus("benign/mixed-text-zh-en.pdf"), &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        assert!(xml.contains("Privacy-first PDF Reader"), "{xml}");
        assert!(xml.contains("隱私優先的"), "{xml}");
        assert!(xml.contains("閱讀器"), "{xml}");
    }

    #[test]
    fn runs_keep_the_font_the_weight_the_slant_the_colour_and_the_size_of_their_letters() {
        let content = "BT /F1 12 Tf 72 720 Td (Plain and ) Tj /F2 12 Tf (bold) Tj /F3 12 Tf ( then italic) Tj ET\n\
BT /F1 24 Tf 1 0 0 rg 72 640 Td (Big red heading) Tj ET\n\
BT /F4 10 Tf 0 0 1 rg 72 560 Td (code) Tj ET";
        let docx = docx_of(&pdf_of(&[(612, 792, content)]), &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        let runs = runs(&xml);
        let find = |text: &str| {
            runs.iter()
                .find(|(_, run)| run.contains(text))
                .unwrap_or_else(|| panic!("{text} in {runs:?}"))
                .0
                .clone()
        };
        let plain = find("Plain and");
        assert!(
            !plain.contains("<w:b/>") && !plain.contains("<w:i/>"),
            "{plain}"
        );
        assert!(plain.contains("w:ascii=\"Arial\""), "{plain}");
        assert!(
            plain.contains("<w:sz w:val=\"24\"/><w:szCs w:val=\"24\"/>"),
            "{plain}"
        );
        assert!(find("bold").contains("<w:b/><w:bCs/>"));
        assert!(find("then italic").contains("<w:i/><w:iCs/>"));
        let heading = find("Big red heading");
        assert!(heading.contains("<w:color w:val=\"FF0000\"/>"), "{heading}");
        assert!(heading.contains("<w:sz w:val=\"48\"/>"), "{heading}");
        let code = find("code");
        assert!(code.contains("w:ascii=\"Courier New\""), "{code}");
        assert!(code.contains("<w:color w:val=\"0000FF\"/>"), "{code}");
        // Black is Word's own: no colour is written for it.
        assert!(!plain.contains("<w:color"), "{plain}");
    }

    #[test]
    fn the_lines_of_a_paragraph_are_joined_by_a_space_but_not_where_the_text_is_chinese() {
        let content =
            "BT /F1 12 Tf 14 TL 72 720 Td (the first line of it) Tj T* (and the second) Tj ET";
        let docx = docx_of(&pdf_of(&[(612, 792, content)]), &[0]);
        let xml = part(&docx, "word/document.xml");
        assert!(xml.contains("the first line of it and the second"), "{xml}");
        // MuPDF decides what a paragraph is; whatever it decides, the words are in order and apart.
        let texts: Vec<String> = runs(&xml).into_iter().map(|(_, text)| text).collect();
        assert_eq!(
            texts.join("").replace("  ", " ").trim(),
            "the first line of it and the second"
        );
    }

    #[test]
    fn markup_in_the_text_is_text_in_the_document() {
        let content = "BT /F1 12 Tf 72 720 Td (a <b> & \"c\" > 'd') Tj ET";
        let docx = docx_of(&pdf_of(&[(612, 792, content)]), &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        // The page's own encoding makes the apostrophe a right single quote.
        assert!(
            xml.contains("a &lt;b&gt; &amp; &quot;c&quot; &gt; \u{2019}d\u{2019}"),
            "{xml}"
        );
    }

    #[test]
    fn each_page_is_a_section_of_its_own_size_in_the_order_asked() {
        let pages = [
            (612, 792, "BT /F1 12 Tf 72 720 Td (first page) Tj ET"),
            (792, 612, "BT /F1 12 Tf 72 500 Td (second page) Tj ET"),
            (300, 400, "BT /F1 12 Tf 20 360 Td (third page) Tj ET"),
        ];
        let pdf = pdf_of(&pages);
        let docx = docx_of(&pdf, &[2, 0, 1]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        let at = |text: &str| xml.find(text).unwrap_or_else(|| panic!("{text} in {xml}"));
        assert!(at("third page") < at("first page") && at("first page") < at("second page"));
        // Three sections: two end with their page's last paragraph, the last is the body's own.
        assert_eq!(xml.matches("<w:sectPr>").count(), 3, "{xml}");
        assert_eq!(xml.matches("<w:pPr><w:sectPr>").count(), 2, "{xml}");
        assert!(xml.ends_with("</w:sectPr></w:body></w:document>"));
        // The sizes, in twentieths of a point, in the order the pages come: 300 x 400 (with a margin
        // of a tenth of the short side), 612 x 792, and the one on its side.
        let sizes: Vec<&str> = xml
            .split("<w:pgSz ")
            .skip(1)
            .map(|s| s.split("/>").next().unwrap())
            .collect();
        assert_eq!(
            sizes,
            [
                "w:w=\"6000\" w:h=\"8000\"",
                "w:w=\"12240\" w:h=\"15840\"",
                "w:w=\"15840\" w:h=\"12240\" w:orient=\"landscape\""
            ]
        );
        assert!(xml.contains("w:left=\"600\""), "{xml}");
        // Only the pages asked for are in it.
        let one = part(&docx_of(&pdf, &[1]), "word/document.xml");
        assert!(
            one.contains("second page")
                && !one.contains("first page")
                && !one.contains("third page")
        );
        assert_eq!(one.matches("<w:sectPr>").count(), 1);
    }

    #[test]
    fn a_page_with_nothing_on_it_is_an_empty_paragraph_that_ends_its_section() {
        let pages = [
            (612, 792, ""),
            (612, 792, "BT /F1 12 Tf 72 720 Td (after) Tj ET"),
        ];
        let docx = docx_of(&pdf_of(&pages), &[0, 1]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        assert!(xml.contains("<w:p><w:pPr><w:sectPr>"), "{xml}");
        assert!(xml.contains("after"));
    }

    #[test]
    fn what_is_not_a_request_for_pages_is_refused() {
        let pdf = pdf_of(&[(612, 792, ""), (612, 792, "")]);
        let doc = PdfDocument::from_bytes(&pdf).unwrap();
        let mut out = Vec::new();
        assert!(matches!(
            doc.docx(&[], false, &mut out),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.docx(&[0, 5], true, &mut out),
            Err(EngineError::PageOutOfRange(5))
        ));
        assert!(matches!(
            doc.docx(&[1, 1], true, &mut out),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(out.is_empty(), "nothing was written");
    }

    #[test]
    fn the_package_has_the_parts_of_a_document_and_nothing_of_who_made_it_or_when() {
        let docx = docx_of(&corpus("benign/mixed-text-zh-en.pdf"), &[0]);
        let files = zip::read(&docx);
        let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            [
                "[Content_Types].xml",
                "_rels/.rels",
                "word/document.xml",
                "word/styles.xml",
                "word/settings.xml",
                "word/_rels/document.xml.rels"
            ]
        );
        for (name, data) in &files {
            assert_well_formed(std::str::from_utf8(data).unwrap());
            let text = String::from_utf8_lossy(data).to_lowercase();
            for word in [
                "author",
                "creator",
                "created",
                "modified",
                "lastmodifiedby",
                "dcterms",
            ] {
                assert!(!text.contains(word), "{word} in {name}");
            }
        }
        // Every part that is used is said to be there, and by what name it is known.
        let types = part(&docx, "[Content_Types].xml");
        assert!(types.contains("/word/document.xml") && types.contains("/word/styles.xml"));
        let rels = part(&docx, "word/_rels/document.xml.rels");
        assert!(rels.contains("Target=\"styles.xml\""));
    }

    /// Word opens a document without this part, or without one of the two mentions of it, in its
    /// compatibility mode (#947).
    fn assert_word_opens_it_in_its_own_mode(docx: &[u8]) {
        assert_eq!(
            part(docx, "word/settings.xml"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
<w:settings xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:compat>\
<w:compatSetting w:name=\"compatibilityMode\" w:uri=\"http://schemas.microsoft.com/office/word\" w:val=\"15\"/>\
</w:compat></w:settings>"
        );
        let types = part(docx, "[Content_Types].xml");
        let mention = "<Override PartName=\"/word/settings.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml\"/>";
        assert_eq!(types.matches(mention).count(), 1, "{types}");
        let rels = part(docx, "word/_rels/document.xml.rels");
        let mention = "<Relationship Id=\"rIdSettings\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings\" Target=\"settings.xml\"/>";
        assert_eq!(rels.matches(mention).count(), 1, "{rels}");
        // No two of the parts are known by one name, and none is outside the file.
        let mut ids: Vec<&str> = rels
            .split(" Id=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap())
            .collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "{rels}");
        assert!(!rels.contains("TargetMode"), "{rels}");
    }

    #[test]
    fn every_kind_of_export_opens_in_word_without_its_compatibility_mode() {
        // Plain text, a picture, tables, columns, headers and footers, blank ones, and lists: the
        // parts of the package are written in more than one way.
        for sample in [
            "mixed-text-zh-en",
            "image-only",
            "docx-paragraphs",
            "docx-bordered-table",
            "docx-borderless-table",
            "docx-two-column",
            "docx-header-footer",
            "docx-mixed-orientation",
            "docx-list",
            "docx-picture-beside-text",
            "docx-vertical-zh",
        ] {
            let pdf = corpus(&format!("benign/{sample}.pdf"));
            let doc = PdfDocument::from_bytes(&pdf).unwrap();
            let pages: Vec<u32> = (0..doc.page_count().unwrap()).collect();
            for keep_layout in [true, false] {
                let docx = docx_with_layout(&pdf, &pages, keep_layout);
                assert_package_invariants(&docx);
                assert_word_opens_it_in_its_own_mode(&docx);
            }
        }
    }

    #[test]
    fn the_text_of_a_table_without_borders_begins_where_the_text_above_it_does() {
        // The edge of a table is at the margin, not the text in it.
        let table = |sample: &str| {
            let docx = docx_with_layout(&corpus(sample), &[0], true);
            let xml = part(&docx, "word/document.xml");
            let table = xml.split("<w:tblPr>").nth(1).expect("a table");
            table.split("</w:tblPr>").next().unwrap().to_owned()
        };
        let borderless = table("benign/docx-borderless-table.pdf");
        // After the width and before the borders, where the schema has it.
        assert!(
            borderless
                .contains(" w:type=\"dxa\"/><w:tblInd w:w=\"-100\" w:type=\"dxa\"/><w:tblBorders>"),
            "{borderless}"
        );
        assert!(
            borderless.contains("<w:left w:w=\"100\" w:type=\"dxa\"/>"),
            "as far as the margin of the cell: {borderless}"
        );
        // The border of the other kind is where the page has it.
        let bordered = table("benign/docx-bordered-table.pdf");
        assert!(!bordered.contains("<w:tblInd"), "{bordered}");
    }

    #[test]
    fn a_picture_is_a_file_of_the_package_and_drawn_where_it_was_met() {
        let mut doc = MuPdfDocument::new();
        let mut page = doc.new_page((612.0, 792.0)).unwrap();
        let mut pixmap = Pixmap::new_with_w_h(&Colorspace::device_rgb(), 40, 30, false).unwrap();
        for (at, sample) in pixmap.samples_mut().iter_mut().enumerate() {
            *sample = (at % 251) as u8;
        }
        page.insert_image(
            &mut doc,
            Rect {
                x0: 100.0,
                y0: 100.0,
                x1: 200.0,
                y1: 175.0,
            },
            PageImageSource::Pixmap(&pixmap),
            InsertImageOptions::default(),
        )
        .unwrap();
        drop(page);
        let mut bytes = Vec::new();
        doc.write_to(&mut bytes).unwrap();

        let docx = docx_of(&bytes, &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        // 100 by 75 points: 12,700 units of Word's own to each.
        assert!(
            xml.contains("<wp:extent cx=\"1270000\" cy=\"952500\"/>"),
            "{xml}"
        );
        assert!(xml.contains("<a:blip r:embed=\"rId2\"/>"), "{xml}");
        let rels = part(&docx, "word/_rels/document.xml.rels");
        assert!(
            rels.contains("Id=\"rId2\"") && rels.contains("Target=\"media/image1.png\""),
            "{rels}"
        );
        let files = zip::read(&docx);
        let (_, png) = files
            .iter()
            .find(|(name, _)| name == "word/media/image1.png")
            .expect("the picture");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn a_picture_wider_than_the_text_is_made_to_fit_it() {
        let mut doc = MuPdfDocument::new();
        let mut page = doc.new_page((612.0, 792.0)).unwrap();
        let pixmap = Pixmap::new_with_w_h(&Colorspace::device_gray(), 10, 10, false).unwrap();
        page.insert_image(
            &mut doc,
            Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 612.0,
                y1: 306.0,
            },
            PageImageSource::Pixmap(&pixmap),
            InsertImageOptions::default(),
        )
        .unwrap();
        drop(page);
        let mut bytes = Vec::new();
        doc.write_to(&mut bytes).unwrap();
        let xml = part(&docx_of(&bytes, &[0]), "word/document.xml");
        // The text is 612 less two margins of 61.2 points wide; the shape stays.
        let width = (612.0f64 - 2.0 * 61.2) * 12_700.0;
        assert!(
            xml.contains(&format!(
                "cx=\"{}\" cy=\"{}\"",
                width.round(),
                (width / 2.0).round()
            )),
            "{xml}"
        );
    }

    #[test]
    fn a_font_with_a_name_that_is_not_text_is_no_trouble() {
        // The binding's way to ask a font its name panics on one that is not UTF-8: found by the
        // fuzzer in the first run. The name is not asked for.
        let content = "BT /F2 12 Tf 72 720 Td (Named in bytes) Tj ET";
        let mut pdf = pdf_of(&[(612, 792, content)]);
        let name = b"Helvetica-Bold";
        let at = pdf
            .windows(name.len())
            .position(|window| window == name)
            .expect("the font");
        pdf[at..at + name.len()].copy_from_slice(b"Bad#FF#FEName0");
        let docx = docx_of(&pdf, &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        assert!(xml.contains("Named in bytes"), "{xml}");
    }

    #[test]
    fn the_symbols_of_a_symbol_font_are_in_the_font_that_has_them() {
        assert_eq!(Family::Symbol.name(), "Symbol");
        assert_eq!(Family::Sans.name(), "Arial");
        assert_eq!(Family::Serif.name(), "Times New Roman");
        assert_eq!(Family::Mono.name(), "Courier New");
    }

    #[test]
    fn only_what_can_be_seen_is_written() {
        for c in ['a', 'é', '中', '漢', ' ', '•', '\u{F0B7}'] {
            assert!(is_kept(c), "{c:?}");
        }
        for c in [
            '\0', '\u{1}', '\n', '\u{7F}', '\u{85}', '\u{AD}', '\u{200B}', '\u{200F}', '\u{202E}',
            '\u{2066}', '\u{FEFF}', '\u{FFFE}',
        ] {
            assert!(!is_kept(c), "{c:?}");
        }
        // Words are not run together across lines, and Chinese has no spaces to begin with.
        assert!(space_between('a', 'b'));
        assert!(!space_between('a', ' '));
        assert!(!space_between('中', '文'));
        assert!(!space_between('a', '文'));
        // A line that ends in a hyphen goes on with a lower-case letter without one, not a capital.
        assert!(!space_between('-', 'a'));
        assert!(space_between('-', 'A'));
    }

    #[test]
    fn mupdf_reads_the_document_back_with_its_words() {
        // A second reader of what was written: MuPDF opens Word documents too. It is not Word, but
        // it takes the package and the markup apart on its own, and finds the same words.
        let pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 12 Tf 72 720 Td (First page of text) Tj ET",
            ),
            (300, 400, "BT /F2 12 Tf 20 360 Td (Second page) Tj ET"),
        ]);
        let docx = docx_of(&pdf, &[0, 1]);
        let doc = mupdf::Document::from_bytes(
            &docx,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )
        .expect("MuPDF opens it");
        let mut text = String::new();
        for number in 0..doc.page_count().expect("pages") {
            let page = doc.load_page(number).expect("page");
            text.push_str(
                &page
                    .to_text_page(TextPageFlags::empty())
                    .unwrap()
                    .to_text()
                    .unwrap(),
            );
        }
        assert!(text.contains("First page of text"), "{text}");
        assert!(text.contains("Second page"), "{text}");
    }

    /// The text of each paragraph of a document, its runs put together.
    fn paragraphs(xml: &str) -> Vec<String> {
        xml.split("<w:p>")
            .skip(1)
            .map(|paragraph| {
                paragraph
                    .split("</w:p>")
                    .next()
                    .unwrap()
                    .split("preserve\">")
                    .skip(1)
                    .map(|text| text.split("</w:t>").next().unwrap())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn a_page_of_headings_and_paragraphs_is_paragraphs_in_reading_order() {
        let content = "BT /F2 24 Tf 72 720 Td (A heading) Tj ET\n\
BT /F1 12 Tf 14 TL 72 680 Td (First paragraph, line one) Tj T* (line two of the first) Tj T* (line three of the first.) Tj ET\n\
BT /F1 12 Tf 14 TL 72 600 Td (Second paragraph, line one) Tj T* (line two of the second.) Tj ET\n\
BT /F1 12 Tf 72 540 Td (hyphen-) Tj 0 -14 Td (ated word) Tj ET";
        let docx = docx_of(&pdf_of(&[(612, 792, content)]), &[0]);
        let xml = part(&docx, "word/document.xml");
        assert_well_formed(&xml);
        let paragraphs = paragraphs(&xml);
        assert_eq!(
            paragraphs[..3],
            [
                "A heading",
                "First paragraph, line one line two of the first line three of the first.",
                "Second paragraph, line one line two of the second."
            ],
            "{paragraphs:?}"
        );
        assert!(
            paragraphs
                .iter()
                .any(|paragraph| paragraph.contains("hyphen-ated word")),
            "{paragraphs:?}"
        );
        // The heading is the big and heavy one.
        let heading = runs(&xml)
            .into_iter()
            .find(|(_, text)| text == "A heading")
            .unwrap()
            .0;
        assert!(
            heading.contains("<w:b/>") && heading.contains("<w:sz w:val=\"48\"/>"),
            "{heading}"
        );
    }

    /// Reads the text MuPDF extracts back from a `.docx` package (second reader).
    fn mupdf_docx_text(docx: &[u8]) -> String {
        let doc = mupdf::Document::from_bytes(
            docx,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        )
        .expect("MuPDF opens docx");
        let mut text = String::new();
        for number in 0..doc.page_count().expect("pages") {
            let page = doc.load_page(number).expect("page");
            text.push_str(
                &page
                    .to_text_page(TextPageFlags::empty())
                    .unwrap()
                    .to_text()
                    .unwrap(),
            );
            text.push('\n');
        }
        text
    }

    /// Checks ZIP integrity (Stored, 1980-01-01 timestamps via `zip::read`), well-formed XML for
    /// every XML part, and no `docProps` or author/timestamp metadata.
    fn assert_package_invariants(docx: &[u8]) {
        let files = zip::read(docx);
        assert!(files.iter().any(|(name, _)| name == "word/document.xml"));
        for (name, data) in &files {
            assert!(
                !name.to_lowercase().contains("docprops"),
                "unexpected metadata part: {name}"
            );
            if name.ends_with(".xml") || name.ends_with(".rels") {
                let xml = std::str::from_utf8(data).expect("UTF-8 XML");
                assert_well_formed(xml);
                let lower = xml.to_lowercase();
                for forbidden in [
                    "author",
                    "creator",
                    "created",
                    "modified",
                    "lastmodifiedby",
                    "dcterms",
                ] {
                    assert!(!lower.contains(forbidden), "{forbidden} in {name}");
                }
            }
        }
    }

    #[test]
    fn layout_mode_preserves_paragraph_alignment_indents_spacing_and_rules() {
        let pdf = corpus("benign/docx-paragraphs.pdf");
        let layout_docx = docx_with_layout(&pdf, &[0], true);
        let plain_docx = docx_with_layout(&pdf, &[0], false);
        assert_package_invariants(&layout_docx);
        assert_package_invariants(&plain_docx);

        let xml = part(&layout_docx, "word/document.xml");
        assert!(xml.contains("<w:jc w:val=\"left\"/>"), "{xml}");
        assert!(xml.contains("<w:jc w:val=\"center\"/>"), "{xml}");
        assert!(xml.contains("<w:jc w:val=\"right\"/>"), "{xml}");
        assert!(xml.contains("<w:jc w:val=\"both\"/>"), "{xml}");
        assert!(xml.contains("w:firstLine="), "{xml}");
        assert!(xml.contains("w:left="), "{xml}");
        assert!(xml.contains("<w:spacing "), "{xml}");
        assert!(xml.contains("<w:pBdr>"), "{xml}");
        assert!(
            !xml.contains("<w:tbl>"),
            "paragraphs must not become a table"
        );

        for docx in [&layout_docx, &plain_docx] {
            let back = mupdf_docx_text(docx);
            for phrase in [
                "Annual Compliance Summary",
                "offline verification steps",
                "first-line indent",
                "Security boundaries remain enforced",
                "Justified body text",
                "Centered Caption Line",
                "Dated: 2026-12-22",
            ] {
                assert!(back.contains(phrase), "missing {phrase:?} in {back:?}");
            }
        }
    }

    #[test]
    fn layout_mode_reconstructs_bordered_tables_with_shading_grid_span_and_v_merge() {
        let pdf = corpus("benign/docx-bordered-table.pdf");
        let layout_docx = docx_with_layout(&pdf, &[0, 1], true);
        let plain_docx = docx_with_layout(&pdf, &[0, 1], false);
        assert_package_invariants(&layout_docx);
        assert_package_invariants(&plain_docx);

        let xml = part(&layout_docx, "word/document.xml");
        assert_eq!(xml.matches("<w:tbl>").count(), 2, "{xml}");
        assert!(xml.contains("<w:tblGrid>"), "{xml}");
        assert!(xml.contains("<w:tcW "), "{xml}");
        assert!(xml.contains("<w:tcBorders>"), "{xml}");
        assert!(xml.contains("<w:shd "), "{xml}");
        assert!(xml.contains("<w:gridSpan w:val=\"3\"/>"), "{xml}");
        assert!(xml.contains("<w:vMerge w:val=\"restart\"/>"), "{xml}");
        assert!(xml.contains("<w:vMerge/>"), "{xml}");

        let plain_xml = part(&plain_docx, "word/document.xml");
        assert!(!plain_xml.contains("<w:tbl>"), "{plain_xml}");

        for docx in [&layout_docx, &plain_docx] {
            let back = mupdf_docx_text(docx);
            for phrase in [
                "Quarterly Expense Summary",
                "Cloud Compute Nodes",
                "(Annual Reserve)",
                "Infrastructure",
                "$3,200",
                "Total Approved Budget",
                "$4,850",
                "Regional Support Roster",
                "APAC",
                "Taipei",
                "Tokyo",
                "EMEA",
                "Frankfurt",
            ] {
                assert!(back.contains(phrase), "missing {phrase:?} in {back:?}");
            }
        }
    }

    #[test]
    fn layout_mode_reconstructs_borderless_tables_and_text_only_has_no_tables() {
        let pdf = corpus("benign/docx-borderless-table.pdf");
        let layout_docx = docx_with_layout(&pdf, &[0], true);
        let plain_docx = docx_with_layout(&pdf, &[0], false);
        assert_package_invariants(&layout_docx);
        assert_package_invariants(&plain_docx);

        let xml = part(&layout_docx, "word/document.xml");
        assert_eq!(xml.matches("<w:tbl>").count(), 1, "{xml}");
        assert!(xml.contains("<w:tblBorders>"), "{xml}");
        assert!(xml.contains("w:val=\"none\""), "{xml}");
        assert_eq!(xml.matches("<w:tr>").count(), 5, "{xml}");
        assert_eq!(xml.matches("<w:gridCol ").count(), 4, "{xml}");

        let plain_xml = part(&plain_docx, "word/document.xml");
        assert!(!plain_xml.contains("<w:tbl>"), "{plain_xml}");

        for docx in [&layout_docx, &plain_docx] {
            let back = mupdf_docx_text(docx);
            for phrase in [
                "Server Inventory (No Borders)",
                "Hostname",
                "worker-01",
                "ap-east-1",
                "archive-01",
                "verifier-01",
                "End of borderless table sample.",
            ] {
                assert!(back.contains(phrase), "missing {phrase:?} in {back:?}");
            }
        }
    }

    #[test]
    fn two_column_articles_are_never_misclassified_as_tables() {
        let mut content = String::new();
        content.push_str("BT /F2 18 Tf 156 740 Td (Two-Column Layout Evaluation Report) Tj ET\n");
        let left_lines = [
            "PDF files store glyphs at explicit page",
            "coordinates without semantic columns.",
            "When exported linearly, left and right",
            "columns often interleave line by line",
            "unless horizontal gaps are segmented.",
        ];
        let right_lines = [
            "Word represents multi-column layouts via",
            "sectPr cols elements so editors can type",
            "naturally and reflow across the gutter.",
            "Gutter spacing should mirror the PDF",
            "column separation of thirty-six points.",
        ];
        for (i, line) in left_lines.iter().enumerate() {
            let y = 660 - (i as i32) * 14;
            let _ = writeln!(content, "BT /F1 10.5 Tf 72 {y} Td ({line}) Tj ET");
        }
        for (i, line) in right_lines.iter().enumerate() {
            let y = 660 - (i as i32) * 14;
            let _ = writeln!(content, "BT /F1 10.5 Tf 324 {y} Td ({line}) Tj ET");
        }
        let pdf = pdf_of(&[(612, 792, &content)]);
        let docx = docx_with_layout(&pdf, &[0], true);
        assert_package_invariants(&docx);
        let xml = part(&docx, "word/document.xml");
        assert!(
            !xml.contains("<w:tbl>"),
            "two-column prose must not become a table: {xml}"
        );
        assert!(
            xml.contains("<w:cols w:num=\"2\""),
            "two-column prose must be reconstructed as a 2-column section: {xml}"
        );
        let back: String = mupdf_docx_text(&docx)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for phrase in [
            "Two-Column Layout Evaluation Report",
            "PDF files store glyphs",
            "Word represents multi-column layouts",
            "thirty-six points.",
        ] {
            assert!(back.contains(phrase), "missing {phrase:?} in {back:?}");
        }
    }

    #[test]
    fn pages_exceeding_layout_limits_fall_back_to_plain_paragraphs() {
        // 1. Table with MAX_TABLE_COLS + 1 columns (33 cols -> 34 vertical lines).
        let mut too_many_cols = String::from("0.5 w 0 0 0 RG\n");
        let cols = layout::MAX_TABLE_COLS + 1;
        for row_y in [700, 680, 660] {
            let _ = writeln!(too_many_cols, "40 {row_y} m {} {row_y} l S", 40 + cols * 16);
        }
        for c in 0..=cols {
            let x = 40 + c * 16;
            let _ = writeln!(too_many_cols, "{x} 700 m {x} 660 l S");
        }
        too_many_cols.push_str("BT /F1 8 Tf 44 686 Td (Wide grid fallback marker) Tj ET\n");

        // 2. Page with > MAX_TABLES_PER_PAGE separate bordered tables.
        let mut too_many_tables = String::from("0.5 w 0 0 0 RG\n");
        for t in 0..=layout::MAX_TABLES_PER_PAGE {
            let y_top = 770 - (t as i32) * 42;
            let y_mid = y_top - 16;
            let y_bot = y_top - 32;
            let _ = writeln!(too_many_tables, "72 {y_top} m 272 {y_top} l S");
            let _ = writeln!(too_many_tables, "72 {y_mid} m 272 {y_mid} l S");
            let _ = writeln!(too_many_tables, "72 {y_bot} m 272 {y_bot} l S");
            let _ = writeln!(too_many_tables, "72 {y_top} m 72 {y_bot} l S");
            let _ = writeln!(too_many_tables, "172 {y_top} m 172 {y_bot} l S");
            let _ = writeln!(too_many_tables, "272 {y_top} m 272 {y_bot} l S");
            let _ = writeln!(
                too_many_tables,
                "BT /F1 9 Tf 78 {} Td (Tbl{t}) Tj ET",
                y_top - 12
            );
        }

        // 3. Page with > MAX_LAYOUT_DRAWING_SEGMENTS lines.
        let mut too_many_lines = String::from("0.5 w 0 0 0 RG\n");
        for i in 0..=layout::MAX_LAYOUT_DRAWING_SEGMENTS {
            let y = 760.0 - (i as f32) * 0.15;
            let _ = writeln!(too_many_lines, "72 {y:.2} m 200 {y:.2} l S");
        }
        too_many_lines.push_str("BT /F1 11 Tf 72 720 Td (Too many segments fallback) Tj ET\n");

        let pdf = pdf_of(&[
            (612, 792, &too_many_cols),
            (612, 792, &too_many_tables),
            (612, 792, &too_many_lines),
        ]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);
        let xml = part(&docx, "word/document.xml");
        assert!(
            !xml.contains("<w:tbl>"),
            "over-limit pages must fall back to plain paragraphs: {xml}"
        );
        let back = mupdf_docx_text(&docx);
        for marker in [
            "Wide grid fallback marker",
            "Tbl0",
            "Tbl16",
            "Too many segments fallback",
        ] {
            assert!(back.contains(marker), "missing {marker:?} in {back:?}");
        }
    }

    #[test]
    fn multiple_separate_bordered_tables_on_one_page_are_both_reconstructed() {
        let mut content = String::from("0.75 w 0 0 0 RG\n");
        for (y_top, label_a, label_b) in [
            (720, "FirstTableA", "FirstTableB"),
            (540, "SecondTableA", "SecondTableB"),
        ] {
            for dy in [0, 24, 48] {
                let _ = writeln!(content, "72 {} m 372 {} l S", y_top - dy, y_top - dy);
            }
            for x in [72, 222, 372] {
                let _ = writeln!(content, "{x} {y_top} m {x} {} l S", y_top - 48);
            }
            let _ = writeln!(
                content,
                "BT /F1 10 Tf 80 {} Td ({label_a}) Tj ET",
                y_top - 16
            );
            let _ = writeln!(
                content,
                "BT /F1 10 Tf 230 {} Td ({label_b}) Tj ET",
                y_top - 16
            );
            let _ = writeln!(content, "BT /F1 10 Tf 80 {} Td (Row2A) Tj ET", y_top - 40);
            let _ = writeln!(content, "BT /F1 10 Tf 230 {} Td (Row2B) Tj ET", y_top - 40);
        }
        let pdf = pdf_of(&[(612, 792, &content)]);
        let docx = docx_with_layout(&pdf, &[0], true);
        assert_package_invariants(&docx);
        let xml = part(&docx, "word/document.xml");
        assert_eq!(xml.matches("<w:tbl>").count(), 2, "{xml}");
        let back = mupdf_docx_text(&docx);
        for word in ["FirstTableA", "FirstTableB", "SecondTableA", "SecondTableB"] {
            assert!(back.contains(word), "missing {word:?} in {back:?}");
        }
    }

    #[test]
    fn layout_mode_reconstructs_two_column_article_with_continuous_sections_and_left_before_right()
    {
        let mut content = String::new();
        content.push_str(
            "BT /F2 18 Tf 156 740 Td (Two-Column Layout Evaluation Report) Tj ET\n\
BT /F3 11 Tf 72 712 Td (Abstract: This synthetic article places a full-width header above two columns.) Tj ET\n\
0.5 w 0.4 0.4 0.4 RG 72 698 m 540 698 l S 0 0 0 RG\n\
BT /F2 13 Tf 72 672 Td (1. Left Column Introduction) Tj ET\n",
        );
        for (i, line) in [
            "PDF files store glyphs at explicit page",
            "coordinates without semantic columns.",
            "When exported linearly, left and right",
            "columns often interleave line by line",
            "unless horizontal gaps are segmented.",
        ]
        .iter()
        .enumerate()
        {
            let y = 650 - (i as i32) * 14;
            let _ = writeln!(content, "BT /F1 10.5 Tf 72 {y} Td ({line}) Tj ET");
        }
        content.push_str("BT /F2 11 Tf 72 560 Td (1.1 Reading Order) Tj ET\n");
        for (i, line) in [
            "Each paragraph inside the left column",
            "must finish completely before the first",
            "line of the right column starts in Word.",
        ]
        .iter()
        .enumerate()
        {
            let y = 540 - (i as i32) * 14;
            let _ = writeln!(content, "BT /F1 10.5 Tf 72 {y} Td ({line}) Tj ET");
        }
        content.push_str("BT /F2 13 Tf 324 672 Td (2. Right Column Analysis) Tj ET\n");
        for (i, line) in [
            "Word represents multi-column layouts via",
            "sectPr cols elements so editors can type",
            "naturally and reflow across the gutter.",
            "Gutter spacing should mirror the PDF",
            "column separation of thirty-six points.",
        ]
        .iter()
        .enumerate()
        {
            let y = 650 - (i as i32) * 14;
            let _ = writeln!(content, "BT /F1 10.5 Tf 324 {y} Td ({line}) Tj ET");
        }
        content.push_str(
            "0.5 w 0.4 0.4 0.4 RG 72 468 m 540 468 l S 0 0 0 RG\n\
BT /F1 10.5 Tf 72 446 Td (Conclusion: This closing paragraph spans the full page width beneath both columns.) Tj ET\n",
        );

        let pdf = pdf_of(&[(612, 792, &content)]);
        let docx = docx_with_layout(&pdf, &[0], true);
        assert_package_invariants(&docx);
        let xml = part(&docx, "word/document.xml");
        assert!(xml.contains("<w:cols w:num=\"2\""), "{xml}");
        assert_eq!(
            xml.matches("<w:type w:val=\"continuous\"/>").count(),
            2,
            "{xml}"
        );
        assert!(xml.contains("<w:br w:type=\"column\"/>"), "{xml}");
        assert!(!xml.contains("<w:tbl>"), "{xml}");

        let pos = |needle: &str| {
            xml.find(needle)
                .unwrap_or_else(|| panic!("missing {needle}"))
        };
        assert!(pos("Two-Column Layout Evaluation Report") < pos("1. Left Column Introduction"));
        assert!(pos("1. Left Column Introduction") < pos("1.1 Reading Order"));
        assert!(pos("1.1 Reading Order") < pos("2. Right Column Analysis"));
        assert!(pos("2. Right Column Analysis") < pos("Conclusion:"));

        let back = mupdf_docx_text(&docx);
        for phrase in [
            "Two-Column Layout Evaluation Report",
            "1. Left Column Introduction",
            "1.1 Reading Order",
            "2. Right Column Analysis",
            "Conclusion:",
        ] {
            assert!(back.contains(phrase), "missing {phrase:?} in {back:?}");
        }
    }

    #[test]
    fn layout_mode_supports_three_columns_and_falls_back_above_max_columns() {
        // 3 columns on A3 landscape (1191 x 842) -> reconstructed as w:cols w:num="3".
        let mut three_col = String::new();
        for (c, x) in [72, 420, 768].into_iter().enumerate() {
            for r in 0..4 {
                let y = 760 - r * 18;
                let _ = writeln!(
                    three_col,
                    "BT /F1 11 Tf {x} {y} Td (Column {c} prose sentence line number {r} in article.) Tj ET"
                );
            }
        }
        // 5 columns (> MAX_COLUMNS = 4) -> falls back to single-column paragraphs (no w:cols).
        let mut five_col = String::new();
        for (c, x) in [40, 260, 480, 700, 920].into_iter().enumerate() {
            for r in 0..4 {
                let y = 760 - r * 18;
                let _ = writeln!(
                    five_col,
                    "BT /F1 10 Tf {x} {y} Td (Col{c} long prose text line {r} here.) Tj ET"
                );
            }
        }

        let pdf3 = pdf_of(&[(1191, 842, &three_col)]);
        let docx3 = docx_with_layout(&pdf3, &[0], true);
        assert_package_invariants(&docx3);
        let xml3 = part(&docx3, "word/document.xml");
        assert!(xml3.contains("<w:cols w:num=\"3\""), "{xml3}");
        assert_eq!(
            xml3.matches("<w:br w:type=\"column\"/>").count(),
            2,
            "{xml3}"
        );
        assert!(!xml3.contains("<w:tbl>"), "{xml3}");

        let pdf5 = pdf_of(&[(1191, 842, &five_col)]);
        let docx5 = docx_with_layout(&pdf5, &[0], true);
        assert_package_invariants(&docx5);
        let xml5 = part(&docx5, "word/document.xml");
        assert!(
            !xml5.contains("<w:cols "),
            "over MAX_COLUMNS must fall back: {xml5}"
        );
        let back5 = mupdf_docx_text(&docx5);
        assert!(back5.contains("Col0 long prose") && back5.contains("Col4 long prose"));
    }

    #[test]
    fn tables_are_never_misclassified_as_multi_column_sections() {
        for sample in [
            "benign/docx-bordered-table.pdf",
            "benign/docx-borderless-table.pdf",
        ] {
            let pdf = corpus(sample);
            let doc = PdfDocument::from_bytes(&pdf).unwrap();
            let pages: Vec<u32> = (0..doc.page_count().unwrap()).collect();
            let docx = docx_with_layout(&pdf, &pages, true);
            assert_package_invariants(&docx);
            let xml = part(&docx, "word/document.xml");
            assert!(xml.contains("<w:tbl>"), "{sample} must stay a table");
            assert!(
                !xml.contains("<w:cols "),
                "{sample} must not become columns"
            );
        }
    }

    fn xml_unescape(s: &str) -> String {
        s.replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&gt;", ">")
            .replace("&lt;", "<")
            .replace("&amp;", "&")
    }

    fn count_non_ws_chars(text: &str, into: &mut std::collections::BTreeMap<char, usize>) {
        for c in text.chars() {
            if is_kept(c) && !c.is_whitespace() {
                *into.entry(c).or_insert(0) += 1;
            }
        }
    }

    fn parse_rel_targets(rels_xml: &str) -> std::collections::BTreeMap<String, String> {
        let mut out = std::collections::BTreeMap::new();
        for chunk in rels_xml.split("<Relationship ").skip(1) {
            let tag = chunk.split("/>").next().unwrap_or("");
            let id = tag.split("Id=\"").nth(1).and_then(|s| s.split('"').next());
            let target = tag
                .split("Target=\"")
                .nth(1)
                .and_then(|s| s.split('"').next());
            if let (Some(id), Some(target)) = (id, target) {
                out.insert(id.to_owned(), target.to_owned());
            }
        }
        out
    }

    /// Parses a `header*.xml` or `footer*.xml` part into its static text runs (outside
    /// `<w:fldSimple>`) and the list of field instructions (`"PAGE"` or `"NUMPAGES"`).
    fn parse_hf_part_tokens(xml: &str) -> (String, Vec<&'static str>) {
        let mut static_text = String::new();
        let mut fields = Vec::new();
        let mut rest = xml;
        while !rest.is_empty() {
            if let Some(fld_at) = rest.find("<w:fldSimple ") {
                let before = &rest[..fld_at];
                for chunk in before.split("<w:t").skip(1) {
                    if let Some(gt) = chunk.find('>')
                        && let Some(end) = chunk[gt + 1..].find("</w:t>")
                    {
                        static_text.push_str(&xml_unescape(&chunk[gt + 1..gt + 1 + end]));
                    }
                }
                let after_open = &rest[fld_at..];
                let end_fld = after_open
                    .find("</w:fldSimple>")
                    .expect("closing fldSimple");
                let fld_block = &after_open[..end_fld];
                if fld_block.contains("w:instr=\" PAGE \"") {
                    fields.push("PAGE");
                } else if fld_block.contains("w:instr=\" NUMPAGES \"") {
                    fields.push("NUMPAGES");
                }
                rest = &after_open[end_fld + "</w:fldSimple>".len()..];
            } else {
                for chunk in rest.split("<w:t").skip(1) {
                    if let Some(gt) = chunk.find('>')
                        && let Some(end) = chunk[gt + 1..].find("</w:t>")
                    {
                        static_text.push_str(&xml_unescape(&chunk[gt + 1..gt + 1 + end]));
                    }
                }
                break;
            }
        }
        (static_text, fields)
    }

    /// Read-back accounting check (ADR 0041 / #878 / #879):
    /// `body text (via MuPDF second reader) + listed bullets and numbers of lists +
    /// sum(header/footer static text * replaced pages) + listed PAGE/NUMPAGES substituted values ==
    /// original PDF text across `pages``.
    /// Returns the listed `(exported_page_idx, field_kind, effective_value)` entries.
    fn assert_readback_accounting(
        pdf: &[u8],
        pages: &[u32],
        docx: &[u8],
    ) -> Vec<(usize, &'static str, u32)> {
        // 1. Original PDF text across exported pages.
        let src_doc = PdfDocument::from_bytes(pdf).expect("open source pdf");
        let mut expected = std::collections::BTreeMap::new();
        for &p in pages {
            let page = src_doc.load_page(p).expect("load source page");
            let tp = page
                .to_text_page(TextPageFlags::PRESERVE_IMAGES | TextPageFlags::COLLECT_STYLES)
                .expect("stext");
            for block in tp.blocks() {
                if block.r#type() == TextBlockType::Text {
                    for line in block.lines() {
                        for ch in line.chars() {
                            if let Some(c) = ch.char().filter(|c| is_kept(*c) && !c.is_whitespace())
                            {
                                *expected.entry(c).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
        }

        // 2. Body text from MuPDF's second reader on the exported `.docx`.
        let mut actual = std::collections::BTreeMap::new();
        let body_text = mupdf_docx_text(docx);
        count_non_ws_chars(&body_text, &mut actual);
        // What Word writes itself in front of the items of lists; MuPDF does not.
        let markers = card_c::list_markers(docx);
        for marker in &markers {
            count_non_ws_chars(marker, &mut actual);
        }

        // 3. Parse sections in `word/document.xml`, tracking Word's page counter, `w:pgNumType
        //    w:start`, and active `headerReference`/`footerReference` (including Word's default
        //    inheritance when a reference is omitted).
        let doc_xml = part(docx, "word/document.xml");
        let rels = parse_rel_targets(&part(docx, "word/_rels/document.xml.rels"));

        let mut page_slots: Vec<(u32, Option<String>, Option<String>)> = Vec::new();
        let mut cur_hdr: Option<String> = None;
        let mut cur_ftr: Option<String> = None;
        let mut cur_page_num: u32 = 0;

        for (s_idx, sect_chunk) in doc_xml.split("<w:sectPr>").skip(1).enumerate() {
            let sect = sect_chunk.split("</w:sectPr>").next().unwrap_or("");
            let is_continuous = sect.contains("<w:type w:val=\"continuous\"/>");
            let hdr_ref = sect
                .split("<w:headerReference ")
                .nth(1)
                .and_then(|s| s.split("r:id=\"").nth(1))
                .and_then(|s| s.split('"').next())
                .map(str::to_owned);
            let ftr_ref = sect
                .split("<w:footerReference ")
                .nth(1)
                .and_then(|s| s.split("r:id=\"").nth(1))
                .and_then(|s| s.split('"').next())
                .map(str::to_owned);
            let pg_start = sect
                .split("<w:pgNumType ")
                .nth(1)
                .and_then(|s| s.split("w:start=\"").nth(1))
                .and_then(|s| s.split('"').next())
                .and_then(|s| s.parse::<u32>().ok());

            if is_continuous {
                assert!(
                    pg_start.is_none(),
                    "continuous section must never restart page numbering: {sect}"
                );
            }
            if let Some(r) = hdr_ref {
                cur_hdr = Some(r);
            }
            if let Some(r) = ftr_ref {
                cur_ftr = Some(r);
            }

            if s_idx == 0 || !is_continuous {
                cur_page_num = pg_start.unwrap_or(cur_page_num + 1);
                page_slots.push((cur_page_num, cur_hdr.clone(), cur_ftr.clone()));
            }
        }
        assert_eq!(
            page_slots.len(),
            pages.len(),
            "exported page section count must equal requested pages"
        );

        let export_total = pages.len() as u32;
        let mut substituted_fields = Vec::new();
        for (pos, (eff_page_num, hdr_rid, ftr_rid)) in page_slots.iter().enumerate() {
            for rid in [hdr_rid.as_deref(), ftr_rid.as_deref()]
                .into_iter()
                .flatten()
            {
                let target = rels
                    .get(rid)
                    .unwrap_or_else(|| panic!("missing relationship for {rid}"));
                let hf_xml = part(docx, &format!("word/{target}"));
                let (static_text, fields) = parse_hf_part_tokens(&hf_xml);
                count_non_ws_chars(&static_text, &mut actual);
                for field in fields {
                    let val = match field {
                        "PAGE" => *eff_page_num,
                        "NUMPAGES" => export_total,
                        _ => unreachable!(),
                    };
                    substituted_fields.push((pos, field, val));
                    count_non_ws_chars(&val.to_string(), &mut actual);
                }
            }
        }

        assert_eq!(
            actual, expected,
            "read-back accounting mismatch (body + markers + hf*pages + fields != original PDF)\nbody={body_text:?}\nmarkers={markers:?}\nfields={substituted_fields:?}"
        );
        substituted_fields
    }

    fn header_footer_pdf(total_pages: usize) -> Vec<u8> {
        let mut specs: Vec<(u32, u32, String)> = Vec::new();
        for i in 0..total_pages {
            let n = i + 1;
            let content = format!(
                "BT /F1 9 Tf 72 758 Td (Technical Specification Draft) Tj ET\n\
BT /F1 9 Tf 460 758 Td (Doc ID: SPEC-2026) Tj ET\n\
0.5 w 0.6 0.6 0.6 RG 72 748 m 540 748 l S 0 0 0 RG\n\
BT /F2 15 Tf 72 700 Td (Section {n}: Overview) Tj ET\n\
BT /F1 11 Tf 72 668 Td (Unique body paragraph marker for page {n}.) Tj ET\n\
0.5 w 0.6 0.6 0.6 RG 72 56 m 540 56 l S 0 0 0 RG\n\
BT /F1 9 Tf 72 42 Td (Privacy-first PDF Reader) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page {n} of {total_pages}) Tj ET\n"
            );
            specs.push((612, 792, content));
        }
        let refs: Vec<(u32, u32, &str)> =
            specs.iter().map(|(w, h, s)| (*w, *h, s.as_str())).collect();
        pdf_of(&refs)
    }

    #[test]
    fn repeating_headers_footers_and_page_numbers_are_promoted_and_pass_readback_accounting() {
        let pdf = header_footer_pdf(3);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);

        let doc_xml = part(&docx, "word/document.xml");
        let ct = part(&docx, "[Content_Types].xml");
        let rels = part(&docx, "word/_rels/document.xml.rels");
        let hdr = part(&docx, "word/header1.xml");
        let ftr = part(&docx, "word/footer1.xml");

        assert!(ct.contains("/word/header1.xml"), "{ct}");
        assert!(ct.contains("/word/footer1.xml"), "{ct}");
        assert!(rels.contains("Target=\"header1.xml\""), "{rels}");
        assert!(rels.contains("Target=\"footer1.xml\""), "{rels}");
        assert!(doc_xml.contains("<w:headerReference "), "{doc_xml}");
        assert!(doc_xml.contains("<w:footerReference "), "{doc_xml}");
        assert!(
            !doc_xml.contains("Technical Specification Draft"),
            "{doc_xml}"
        );
        assert!(!doc_xml.contains("Privacy-first PDF Reader"), "{doc_xml}");
        assert!(hdr.contains("Technical Specification Draft"), "{hdr}");
        assert!(hdr.contains("Doc ID: SPEC-2026"), "{hdr}");
        assert!(hdr.contains("<w:pBdr><w:bottom "), "{hdr}");
        assert!(ftr.contains("Privacy-first PDF Reader"), "{ftr}");
        assert!(ftr.contains("w:instr=\" PAGE \""), "{ftr}");
        assert!(ftr.contains("w:instr=\" NUMPAGES \""), "{ftr}");
        assert!(ftr.contains("<w:pBdr><w:top "), "{ftr}");

        let fields = assert_readback_accounting(&pdf, &[0, 1, 2], &docx);
        assert_eq!(
            fields,
            vec![
                (0, "PAGE", 1),
                (0, "NUMPAGES", 3),
                (1, "PAGE", 2),
                (1, "NUMPAGES", 3),
                (2, "PAGE", 3),
                (2, "NUMPAGES", 3),
            ]
        );
    }

    #[test]
    fn varying_non_page_numbers_in_top_or_bottom_zone_are_never_merged_into_headers() {
        let p1 = "BT /F1 9 Tf 72 758 Td (Invoice 1001) Tj ET\n\
BT /F1 9 Tf 440 758 Td (Date: 2026-12-01) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Line items for customer A.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Chapter 1) Tj ET\n";
        let p2 = "BT /F1 9 Tf 72 758 Td (Invoice 1002) Tj ET\n\
BT /F1 9 Tf 440 758 Td (Date: 2026-12-02) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Line items for customer B.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Chapter 2) Tj ET\n";
        let p3 = "BT /F1 9 Tf 72 758 Td (Invoice 1003) Tj ET\n\
BT /F1 9 Tf 440 758 Td (Date: 2026-12-03) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Line items for customer C.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Chapter 3) Tj ET\n";
        let pdf = pdf_of(&[(612, 792, p1), (612, 792, p2), (612, 792, p3)]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);

        let files = zip::read(&docx);
        assert!(
            !files
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer")),
            "varying non-page numbers must not create header/footer parts"
        );
        let xml = part(&docx, "word/document.xml");
        for expected in [
            "Invoice 1001",
            "Invoice 1002",
            "Invoice 1003",
            "2026-12-01",
            "2026-12-02",
            "2026-12-03",
            "Chapter 1",
            "Chapter 2",
            "Chapter 3",
        ] {
            assert!(xml.contains(expected), "missing {expected:?} in body");
        }
        let fields = assert_readback_accounting(&pdf, &[0, 1, 2], &docx);
        assert!(fields.is_empty());
    }

    #[test]
    fn distinct_headers_and_footers_across_pages_are_not_promoted() {
        let pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Alpha Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Alpha body text.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Alpha Footer) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Beta Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Beta body text.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Beta Footer) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Gamma Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Gamma body text.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Gamma Footer) Tj ET\n",
            ),
        ]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);
        let files = zip::read(&docx);
        assert!(
            !files
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer")),
            "non-repeating headers/footers must remain in body"
        );
        let fields = assert_readback_accounting(&pdf, &[0, 1, 2], &docx);
        assert!(fields.is_empty());
    }

    #[test]
    fn chinese_and_decorated_page_numbers_are_recognized_and_wrong_totals_are_rejected() {
        let dash_pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Dash page one body.) Tj ET\n\
BT /F1 9 Tf 294 42 Td (- 1 -) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Dash page two body.) Tj ET\n\
BT /F1 9 Tf 294 42 Td (- 2 -) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Dash page three body.) Tj ET\n\
BT /F1 9 Tf 294 42 Td (- 3 -) Tj ET\n",
            ),
        ]);
        let dash_docx = docx_with_layout(&dash_pdf, &[0, 1, 2], true);
        assert_package_invariants(&dash_docx);
        let dash_ftr = part(&dash_docx, "word/footer1.xml");
        assert!(dash_ftr.contains("w:instr=\" PAGE \""), "{dash_ftr}");
        assert!(dash_ftr.contains("<w:jc w:val=\"center\"/>"), "{dash_ftr}");
        let dash_fields = assert_readback_accounting(&dash_pdf, &[0, 1, 2], &dash_docx);
        assert_eq!(
            dash_fields,
            vec![(0, "PAGE", 1), (1, "PAGE", 2), (2, "PAGE", 3)]
        );

        let cjk_lines = [
            ("第一頁正文內容", "第 1 頁，共 3 頁"),
            ("第二頁正文內容", "第 2 頁，共 3 頁"),
            ("第三頁正文內容", "第 3 頁，共 3 頁"),
        ];
        let mut chars: Vec<u16> = cjk_lines
            .iter()
            .flat_map(|(a, b)| a.chars().chain(b.chars()))
            .map(|c| c as u16)
            .collect();
        chars.sort_unstable();
        chars.dedup();
        let bfchars: String = chars
            .iter()
            .map(|c| format!("<{c:04X}> <{c:04X}>\n"))
            .collect();
        let to_unicode = format!(
            "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n\
/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n\
1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n\
{} beginbfchar\n{bfchars}endbfchar\n\
endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n",
            chars.len()
        );
        let hex16 = |s: &str| -> String {
            let mut h = String::new();
            for u in s.encode_utf16() {
                let _ = write!(h, "{u:04X}");
            }
            h
        };
        let mut objects: Vec<String> = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [7 0 R 9 0 R 11 0 R] /Count 3 >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{to_unicode}\nendstream", to_unicode.len()),
            "<< /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >>".to_owned(),
            "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU /CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >> /FontDescriptor 4 0 R >>".to_owned(),
            "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-H /DescendantFonts [5 0 R] /ToUnicode 3 0 R >>".to_owned(),
        ];
        for (i, (body_s, ftr_s)) in cjk_lines.iter().enumerate() {
            let content_obj_num = 8 + 2 * i;
            let content = format!(
                "BT /F2 12 Tf 72 680 Td <{}> Tj ET\nBT /F2 9 Tf 260 42 Td <{}> Tj ET\n",
                hex16(body_s),
                hex16(ftr_s)
            );
            objects.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F2 6 0 R >> >> /Contents {content_obj_num} 0 R >>"
            ));
            objects.push(format!(
                "<< /Length {} >>\nstream\n{content}\nendstream",
                content.len()
            ));
        }
        let mut cjk_pdf = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (idx, obj) in objects.iter().enumerate() {
            offs.push(cjk_pdf.len());
            cjk_pdf.extend_from_slice(format!("{} 0 obj\n{obj}\nendobj\n", idx + 1).as_bytes());
        }
        let xref = cjk_pdf.len();
        cjk_pdf.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for off in offs {
            cjk_pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        cjk_pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        let cjk_docx = docx_with_layout(&cjk_pdf, &[0, 1, 2], true);
        assert_package_invariants(&cjk_docx);
        let cjk_ftr = part(&cjk_docx, "word/footer1.xml");
        assert!(cjk_ftr.contains("w:instr=\" PAGE \""), "{cjk_ftr}");
        assert!(cjk_ftr.contains("w:instr=\" NUMPAGES \""), "{cjk_ftr}");
        assert!(
            cjk_ftr.contains('第') && cjk_ftr.contains('共'),
            "{cjk_ftr}"
        );
        let cjk_fields = assert_readback_accounting(&cjk_pdf, &[0, 1, 2], &cjk_docx);
        assert_eq!(
            cjk_fields,
            vec![
                (0, "PAGE", 1),
                (0, "NUMPAGES", 3),
                (1, "PAGE", 2),
                (1, "NUMPAGES", 3),
                (2, "PAGE", 3),
                (2, "NUMPAGES", 3),
            ]
        );

        let wrong_tot_pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Body A.) Tj ET\nBT /F1 9 Tf 480 42 Td (Page 1 of 99) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Body B.) Tj ET\nBT /F1 9 Tf 480 42 Td (Page 2 of 99) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Body C.) Tj ET\nBT /F1 9 Tf 480 42 Td (Page 3 of 99) Tj ET\n",
            ),
        ]);
        let wrong_tot_docx = docx_with_layout(&wrong_tot_pdf, &[0, 1, 2], true);
        assert_package_invariants(&wrong_tot_docx);
        let wrong_files = zip::read(&wrong_tot_docx);
        assert!(
            !wrong_files.iter().any(|(n, _)| n.contains("footer")),
            "wrong total page count must stay in body"
        );
        assert!(assert_readback_accounting(&wrong_tot_pdf, &[0, 1, 2], &wrong_tot_docx).is_empty());
    }

    #[test]
    fn partial_export_uses_pg_num_start_and_keeps_literal_total_while_reversed_stays_literal() {
        let pdf10 = header_footer_pdf(10);
        let partial_docx = docx_with_layout(&pdf10, &[2, 3, 4], true);
        assert_package_invariants(&partial_docx);
        let partial_doc = part(&partial_docx, "word/document.xml");
        let partial_ftr = part(&partial_docx, "word/footer1.xml");
        assert!(
            partial_doc.contains("<w:pgNumType w:start=\"3\"/>"),
            "{partial_doc}"
        );
        assert!(partial_ftr.contains("w:instr=\" PAGE \""), "{partial_ftr}");
        assert!(
            !partial_ftr.contains("w:instr=\" NUMPAGES \""),
            "NUMPAGES would display 3 instead of 10: {partial_ftr}"
        );
        assert!(partial_ftr.contains("10"), "{partial_ftr}");
        let partial_fields = assert_readback_accounting(&pdf10, &[2, 3, 4], &partial_docx);
        assert_eq!(
            partial_fields,
            vec![(0, "PAGE", 3), (1, "PAGE", 4), (2, "PAGE", 5)]
        );

        let rev_docx = docx_with_layout(&pdf10, &[4, 3, 2], true);
        assert_package_invariants(&rev_docx);
        let rev_doc = part(&rev_docx, "word/document.xml");
        assert!(rev_doc.contains("Page 5 of 10"), "{rev_doc}");
        assert!(rev_doc.contains("Page 4 of 10"), "{rev_doc}");
        assert!(rev_doc.contains("Page 3 of 10"), "{rev_doc}");
        assert!(!rev_doc.contains("<w:pgNumType"), "{rev_doc}");
        let rev_fields = assert_readback_accounting(&pdf10, &[4, 3, 2], &rev_docx);
        assert!(rev_fields.is_empty());

        let gap_docx = docx_with_layout(&pdf10, &[0, 2, 4], true);
        assert_package_invariants(&gap_docx);
        let gap_doc = part(&gap_docx, "word/document.xml");
        assert!(gap_doc.contains("Page 1 of 10"), "{gap_doc}");
        assert!(gap_doc.contains("Page 3 of 10"), "{gap_doc}");
        assert!(gap_doc.contains("Page 5 of 10"), "{gap_doc}");
        assert!(assert_readback_accounting(&pdf10, &[0, 2, 4], &gap_docx).is_empty());
    }

    #[test]
    fn cover_page_offset_and_continuous_section_breaks_do_not_restart_page_numbers() {
        let cover = "BT /F2 22 Tf 180 500 Td (Annual Security Report Cover) Tj ET\n";
        let mut two_col_p1 = String::from(
            "BT /F1 9 Tf 72 758 Td (Security Report Header) Tj ET\n\
BT /F2 16 Tf 160 720 Td (Two-Column Numbered Page One) Tj ET\n",
        );
        for i in 0..4 {
            let y = 660 - i * 16;
            let _ = writeln!(
                two_col_p1,
                "BT /F1 10.5 Tf 72 {y} Td (Left column prose paragraph line number {i} here.) Tj ET"
            );
            let _ = writeln!(
                two_col_p1,
                "BT /F1 10.5 Tf 324 {y} Td (Right column prose paragraph line number {i} here.) Tj ET"
            );
        }
        two_col_p1.push_str(
            "BT /F1 10.5 Tf 72 560 Td (Full-width closing summary beneath both columns on page one.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 1 of 3) Tj ET\n",
        );
        let p2 = "BT /F1 9 Tf 72 758 Td (Security Report Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Second numbered body page content.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 2 of 3) Tj ET\n";
        let landscape_no_hf =
            "BT /F2 14 Tf 72 520 Td (Landscape Appendix Without Header Or Footer) Tj ET\n";

        let pdf = pdf_of(&[
            (612, 792, cover),
            (612, 792, &two_col_p1),
            (612, 792, p2),
            (792, 612, landscape_no_hf),
        ]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2, 3], true);
        assert_package_invariants(&docx);

        let doc_xml = part(&docx, "word/document.xml");
        assert!(doc_xml.contains("<w:cols w:num=\"2\""), "{doc_xml}");
        assert!(
            doc_xml.contains("<w:type w:val=\"continuous\"/>"),
            "{doc_xml}"
        );
        assert!(doc_xml.contains("w:orient=\"landscape\""), "{doc_xml}");
        assert_eq!(
            doc_xml.matches("<w:pgNumType w:start=\"1\"/>").count(),
            1,
            "{doc_xml}"
        );
        assert!(doc_xml.contains("rIdBlankHdr"), "{doc_xml}");
        assert!(doc_xml.contains("rIdBlankFtr"), "{doc_xml}");
        let ftr = part(&docx, "word/footer1.xml");
        assert!(ftr.contains("w:instr=\" PAGE \""), "{ftr}");
        assert!(
            !ftr.contains("w:instr=\" NUMPAGES \""),
            "NUMPAGES would be 4 instead of 3: {ftr}"
        );
        let fields = assert_readback_accounting(&pdf, &[0, 1, 2, 3], &docx);
        assert_eq!(fields, vec![(1, "PAGE", 1), (2, "PAGE", 2)]);
    }

    /// Two pages with `texts` (place and words) and the rule from 72 to `rule_x1` as their header,
    /// around a body of one line `body`: the `w:pPr` of the header, and of the section `w:pgMar`.
    fn header_with_tabs(
        texts: &[(u32, &str)],
        rule_x1: Option<u32>,
        body: (u32, &str),
    ) -> [String; 2] {
        let page = |n: u32| {
            let mut content = String::new();
            for (x, text) in texts {
                let _ = writeln!(content, "BT /F1 9 Tf {x} 758 Td ({text}) Tj ET");
            }
            if let Some(x1) = rule_x1 {
                let _ = writeln!(content, "0.5 w 72 748 m {x1} 748 l S");
            }
            let (x, text) = body;
            let _ = writeln!(content, "BT /F1 11 Tf {x} 668 Td ({text} {n}.) Tj ET");
            content
        };
        let (one, two) = (page(1), page(2));
        let pdf = pdf_of(&[(612, 792, &one), (612, 792, &two)]);
        let docx = docx_with_layout(&pdf, &[0, 1], true);
        assert_package_invariants(&docx);
        let header = part(&docx, "word/header1.xml");
        let ppr = header.split("<w:pPr>").nth(1).expect("a paragraph");
        let document = part(&docx, "word/document.xml");
        let margins = document.split("<w:pgMar ").nth(1).expect("a section");
        [
            ppr.split("</w:pPr>").next().unwrap().to_owned(),
            margins.split("/>").next().unwrap().to_owned(),
        ]
    }

    #[test]
    fn a_tab_of_a_header_past_the_text_is_not_past_its_paragraph() {
        // Word moves a tab past the end of the paragraph back to it (#947). The text of the page ends
        // at 532 points, the header and the rules at 540.
        let hf = corpus("benign/docx-header-footer.pdf");
        let docx = docx_with_layout(&hf, &[0, 1, 2], true);
        assert!(part(&docx, "word/document.xml").contains(" w:right=\"1600\" "));
        for (file, tab, indent) in [("header1", 9361, 161), ("footer1", 9241, 160)] {
            let xml = part(&docx, &format!("word/{file}.xml"));
            // In the order of the schema: pBdr, tabs, spacing, ind.
            let end = format!(
                "</w:pBdr><w:tabs><w:tab w:val=\"right\" w:pos=\"{tab}\"/></w:tabs>\
<w:spacing w:before=\"0\" w:after=\"0\"/><w:ind w:right=\"-{indent}\"/></w:pPr>"
            );
            assert!(xml.contains(&end), "{end} is not in {xml}");
        }

        // A body much narrower than the header, which begins further right, too: the paragraph ends
        // where the header does on the page, not as much further right.
        let texts = [
            (40, "Left words"),
            (285, "In the middle"),
            (530, "Right words"),
        ];
        let [ppr, margins] = header_with_tabs(&texts, None, (200, "Narrow body"));
        assert!(margins.contains("w:right=\"1600\""), "{margins}");
        assert!(
            ppr.contains("w:val=\"center\"") && ppr.contains("w:val=\"right\""),
            "{ppr}"
        );
        let indent = ppr.split("<w:ind w:right=\"-").nth(1).expect("an indent");
        let indent: i64 = indent.split('"').next().unwrap().parse().unwrap();
        // The last words are 47.5 points wide, so they end at 577.5: 45.5 into the margin.
        assert_eq!(indent, 910, "{ppr}");
    }

    #[test]
    fn a_header_that_fits_the_text_has_no_indent() {
        let texts = [(72, "Left words"), (460, "Doc ID: SPEC-2026")];
        let long = "A line of the body that is a little longer than the header above it, on both of the two pages it is on, as here";
        for (texts, body) in [
            (&texts[..], (72, long)),
            // One text alone is aligned without a tab.
            (&texts[1..], (72, "Short body")),
        ] {
            let [ppr, _] = header_with_tabs(texts, Some(540), body);
            assert!(!ppr.contains("<w:ind"), "{ppr}");
        }
    }

    #[test]
    fn header_footer_limits_fall_back_cleanly_to_body_paragraphs() {
        let four_hdr_lines = "BT /F1 8 Tf 72 775 Td (Header Line 1) Tj ET\n\
BT /F1 8 Tf 72 762 Td (Header Line 2) Tj ET\n\
BT /F1 8 Tf 72 749 Td (Header Line 3) Tj ET\n\
BT /F1 8 Tf 72 736 Td (Header Line 4) Tj ET\n\
BT /F1 11 Tf 72 600 Td (Main body content.) Tj ET\n";
        let pdf_lines = pdf_of(&[(612, 792, four_hdr_lines), (612, 792, four_hdr_lines)]);
        let docx_lines = docx_with_layout(&pdf_lines, &[0, 1], true);
        assert_package_invariants(&docx_lines);
        assert!(
            !zip::read(&docx_lines)
                .iter()
                .any(|(n, _)| n.contains("header")),
            "> MAX_HF_LINES must fall back to body"
        );
        assert!(assert_readback_accounting(&pdf_lines, &[0, 1], &docx_lines).is_empty());

        let page_count = hf::MAX_HF_ANALYSIS_PAGES + 1;
        let many_pages: Vec<(u32, u32, String)> = (0..page_count)
            .map(|i| {
                (
                    612,
                    792,
                    format!(
                        "BT /F1 9 Tf 72 758 Td (Repeating Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Page body {i}.) Tj ET\n"
                    ),
                )
            })
            .collect();
        let many_refs: Vec<(u32, u32, &str)> = many_pages
            .iter()
            .map(|(w, h, s)| (*w, *h, s.as_str()))
            .collect();
        let pdf_many = pdf_of(&many_refs);
        let page_indices: Vec<u32> = (0..page_count as u32).collect();
        let docx_many = docx_with_layout(&pdf_many, &page_indices, true);
        assert_package_invariants(&docx_many);
        assert!(
            !zip::read(&docx_many)
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer")),
            "> MAX_HF_ANALYSIS_PAGES must fall back to Card A"
        );
        assert!(part(&docx_many, "word/document.xml").contains("Repeating Header"));

        let mut many_hf_specs: Vec<(u32, u32, String)> = Vec::new();
        for g in 0..=hf::MAX_HF_PARTS {
            for copy in 0..2 {
                many_hf_specs.push((
                    612,
                    792,
                    format!(
                        "BT /F1 9 Tf 72 758 Td (Distinct Header Group {g}) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Body for group {g} copy {copy}.) Tj ET\n"
                    ),
                ));
            }
        }
        let many_hf_refs: Vec<(u32, u32, &str)> = many_hf_specs
            .iter()
            .map(|(w, h, s)| (*w, *h, s.as_str()))
            .collect();
        let pdf_parts = pdf_of(&many_hf_refs);
        let part_indices: Vec<u32> = (0..many_hf_specs.len() as u32).collect();
        let docx_parts = docx_with_layout(&pdf_parts, &part_indices, true);
        assert_package_invariants(&docx_parts);
        assert!(
            !zip::read(&docx_parts)
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer")),
            "> MAX_HF_PARTS must fall back to Card A"
        );
        assert!(part(&docx_parts, "word/document.xml").contains("Distinct Header Group 0"));
    }

    #[test]
    fn non_one_starting_page_number_uses_pg_num_start_and_fallback_page_unlinks_header() {
        // 1. Original PDF starts numbering at 5 ("Page 5", "Page 6", "Page 7").
        let start5_pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Chapter Excerpt) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Excerpt body one.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 5) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Chapter Excerpt) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Excerpt body two.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 6) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 72 758 Td (Chapter Excerpt) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Excerpt body three.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 7) Tj ET\n",
            ),
        ]);
        let start5_docx = docx_with_layout(&start5_pdf, &[0, 1, 2], true);
        assert_package_invariants(&start5_docx);
        let start5_doc = part(&start5_docx, "word/document.xml");
        assert!(
            start5_doc.contains("<w:pgNumType w:start=\"5\"/>"),
            "{start5_doc}"
        );
        let start5_fields = assert_readback_accounting(&start5_pdf, &[0, 1, 2], &start5_docx);
        assert_eq!(
            start5_fields,
            vec![(0, "PAGE", 5), (1, "PAGE", 6), (2, "PAGE", 7)]
        );

        // 2. Page 1 exceeds MAX_TABLE_COLS after headed page 0 -> falls back to plain paragraphs
        //    and unlinks header with blank part so the header is not duplicated on page 1.
        let headed_0 = "BT /F1 9 Tf 72 758 Td (Shared Doc Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Normal body page one.) Tj ET\n";
        let headed_2 = "BT /F1 9 Tf 72 758 Td (Shared Doc Header) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Normal body page three.) Tj ET\n";
        let mut fallback_page =
            String::from("BT /F1 9 Tf 72 758 Td (Shared Doc Header) Tj ET\n0.5 w 0 0 0 RG\n");
        let cols = layout::MAX_TABLE_COLS + 1;
        for row_y in [700, 680, 660] {
            let _ = writeln!(fallback_page, "40 {row_y} m {} {row_y} l S", 40 + cols * 16);
        }
        for c in 0..=cols {
            let x = 40 + c * 16;
            let _ = writeln!(fallback_page, "{x} 700 m {x} 660 l S");
        }
        fallback_page.push_str("BT /F1 8 Tf 44 686 Td (Fallback page text) Tj ET\n");

        let mix_pdf = pdf_of(&[
            (612, 792, headed_0),
            (612, 792, &fallback_page),
            (612, 792, headed_2),
        ]);
        let mix_docx = docx_with_layout(&mix_pdf, &[0, 1, 2], true);
        assert_package_invariants(&mix_docx);
        let mix_doc = part(&mix_docx, "word/document.xml");
        assert!(mix_doc.contains("rIdBlankHdr"), "{mix_doc}");
        assert!(assert_readback_accounting(&mix_pdf, &[0, 1, 2], &mix_docx).is_empty());
    }

    #[test]
    fn card_b_corpus_samples_and_anti_examples_pass_structure_and_readback_accounting() {
        // 1. Two-column article corpus sample.
        let two_col_pdf = corpus("benign/docx-two-column.pdf");
        let two_col_docx = docx_with_layout(&two_col_pdf, &[0], true);
        assert_package_invariants(&two_col_docx);
        let two_col_xml = part(&two_col_docx, "word/document.xml");
        assert!(two_col_xml.contains("<w:cols w:num=\"2\""), "{two_col_xml}");
        assert_eq!(
            two_col_xml
                .matches("<w:type w:val=\"continuous\"/>")
                .count(),
            2
        );
        assert!(two_col_xml.contains("<w:br w:type=\"column\"/>"));
        assert!(!two_col_xml.contains("<w:tbl>"));
        let at = |s: &str| two_col_xml.find(s).unwrap_or_else(|| panic!("missing {s}"));
        assert!(at("Two-Column Layout Evaluation Report") < at("1. Left Column Introduction"));
        assert!(at("1. Left Column Introduction") < at("1.1 Reading Order"));
        assert!(at("1.1 Reading Order") < at("2. Right Column Analysis"));
        assert!(at("2. Right Column Analysis") < at("2.1 Mixed Width Sections"));
        assert!(at("2.1 Mixed Width Sections") < at("Conclusion:"));
        assert!(assert_readback_accounting(&two_col_pdf, &[0], &two_col_docx).is_empty());

        // 2. English repeating header/footer with Page N of 3.
        let hf_pdf = corpus("benign/docx-header-footer.pdf");
        let hf_docx = docx_with_layout(&hf_pdf, &[0, 1, 2], true);
        assert_package_invariants(&hf_docx);
        let hf_doc = part(&hf_docx, "word/document.xml");
        assert!(!hf_doc.contains("Technical Specification Draft"));
        assert!(!hf_doc.contains("Privacy-first PDF Reader"));
        let hf_hdr = part(&hf_docx, "word/header1.xml");
        let hf_ftr = part(&hf_docx, "word/footer1.xml");
        assert!(hf_hdr.contains("Technical Specification Draft"));
        assert!(hf_hdr.contains("Doc ID: SPEC-2026"));
        assert!(hf_ftr.contains("Privacy-first PDF Reader"));
        assert!(hf_ftr.contains("w:instr=\" PAGE \""));
        assert!(hf_ftr.contains("w:instr=\" NUMPAGES \""));
        let hf_fields = assert_readback_accounting(&hf_pdf, &[0, 1, 2], &hf_docx);
        assert_eq!(
            hf_fields,
            vec![
                (0, "PAGE", 1),
                (0, "NUMPAGES", 3),
                (1, "PAGE", 2),
                (1, "NUMPAGES", 3),
                (2, "PAGE", 3),
                (2, "NUMPAGES", 3),
            ]
        );

        // 3. Chinese repeating header/footer: full, partial middle [1, 2, 3], and reversed [3, 2, 1].
        let zh_pdf = corpus("benign/docx-header-footer-zh.pdf");
        let zh_full = docx_with_layout(&zh_pdf, &[0, 1, 2, 3, 4], true);
        assert_package_invariants(&zh_full);
        let zh_full_ftr = part(&zh_full, "word/footer1.xml");
        assert!(zh_full_ftr.contains("w:instr=\" PAGE \""));
        assert!(zh_full_ftr.contains("w:instr=\" NUMPAGES \""));
        let zh_full_fields = assert_readback_accounting(&zh_pdf, &[0, 1, 2, 3, 4], &zh_full);
        assert_eq!(zh_full_fields.len(), 10);

        let zh_part = docx_with_layout(&zh_pdf, &[1, 2, 3], true);
        assert_package_invariants(&zh_part);
        let zh_part_doc = part(&zh_part, "word/document.xml");
        let zh_part_ftr = part(&zh_part, "word/footer1.xml");
        assert!(zh_part_doc.contains("<w:pgNumType w:start=\"2\"/>"));
        assert!(zh_part_ftr.contains("w:instr=\" PAGE \""));
        assert!(!zh_part_ftr.contains("w:instr=\" NUMPAGES \""));
        assert!(zh_part_ftr.contains('5'));
        let zh_part_fields = assert_readback_accounting(&zh_pdf, &[1, 2, 3], &zh_part);
        assert_eq!(
            zh_part_fields,
            vec![(0, "PAGE", 2), (1, "PAGE", 3), (2, "PAGE", 4)]
        );

        let zh_rev = docx_with_layout(&zh_pdf, &[3, 2, 1], true);
        assert_package_invariants(&zh_rev);
        let zh_rev_doc = part(&zh_rev, "word/document.xml");
        assert!(!zh_rev_doc.contains("<w:pgNumType"));
        assert!(zh_rev_doc.contains("第 4 頁，共 5 頁"));
        assert!(zh_rev_doc.contains("第 3 頁，共 5 頁"));
        assert!(zh_rev_doc.contains("第 2 頁，共 5 頁"));
        assert!(assert_readback_accounting(&zh_pdf, &[3, 2, 1], &zh_rev).is_empty());

        // 4. Mixed paper sizes + landscape + unlinked blank header/footer on landscape pages.
        let mixed_pdf = corpus("benign/docx-mixed-orientation.pdf");
        let mixed_docx = docx_with_layout(&mixed_pdf, &[0, 1, 2, 3], true);
        assert_package_invariants(&mixed_docx);
        let mixed_doc = part(&mixed_docx, "word/document.xml");
        assert_eq!(mixed_doc.matches("w:orient=\"landscape\"").count(), 2);
        assert!(mixed_doc.contains("rIdBlankHdr"));
        assert!(mixed_doc.contains("rIdBlankFtr"));
        let mixed_fields = assert_readback_accounting(&mixed_pdf, &[0, 1, 2, 3], &mixed_docx);
        assert_eq!(mixed_fields, vec![(0, "PAGE", 1), (1, "PAGE", 2)]);

        // 5. Anti-example: varying invoice/date/chapter numbers must stay in body.
        let var_pdf = corpus("benign/docx-varying-header-numbers.pdf");
        let var_docx = docx_with_layout(&var_pdf, &[0, 1, 2], true);
        assert_package_invariants(&var_docx);
        assert!(
            !zip::read(&var_docx)
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer"))
        );
        assert!(assert_readback_accounting(&var_pdf, &[0, 1, 2], &var_docx).is_empty());

        // 6. Anti-example: distinct headers/footers per page must stay in body.
        let dist_pdf = corpus("benign/docx-distinct-headers.pdf");
        let dist_docx = docx_with_layout(&dist_pdf, &[0, 1, 2], true);
        assert_package_invariants(&dist_docx);
        assert!(
            !zip::read(&dist_docx)
                .iter()
                .any(|(n, _)| n.contains("header") || n.contains("footer"))
        );
        assert!(assert_readback_accounting(&dist_pdf, &[0, 1, 2], &dist_docx).is_empty());
    }

    #[test]
    fn header_and_footer_page_numbers_with_mid_doc_restart_keep_longer_group() {
        // Case A: header numbers every page "Page 1 of 6" .. "Page 6 of 6", while footer restarts
        // at "1", "2", "3" from page 4 onward. Word has only one page counter, so keeping both
        // would make the header show "Page 1 of 6" on page 4. The longer group (header) stays
        // promoted and the footer numbers stay literal in the body.
        let mut specs: Vec<(u32, u32, String)> = Vec::new();
        for i in 0..6 {
            let n = i + 1;
            let mut content = format!(
                "BT /F1 9 Tf 460 758 Td (Page {n} of 6) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Document body paragraph for page {n}.) Tj ET\n"
            );
            if i >= 3 {
                let sub = i - 2;
                let _ = writeln!(content, "BT /F1 9 Tf 298 42 Td ({sub}) Tj ET");
            }
            specs.push((612, 792, content));
        }
        let refs: Vec<(u32, u32, &str)> =
            specs.iter().map(|(w, h, s)| (*w, *h, s.as_str())).collect();
        let pdf = pdf_of(&refs);
        let pages = [0, 1, 2, 3, 4, 5];
        let docx = docx_with_layout(&pdf, &pages, true);
        assert_package_invariants(&docx);

        let fields = assert_readback_accounting(&pdf, &pages, &docx);
        assert_eq!(
            fields,
            vec![
                (0, "PAGE", 1),
                (0, "NUMPAGES", 6),
                (1, "PAGE", 2),
                (1, "NUMPAGES", 6),
                (2, "PAGE", 3),
                (2, "NUMPAGES", 6),
                (3, "PAGE", 4),
                (3, "NUMPAGES", 6),
                (4, "PAGE", 5),
                (4, "NUMPAGES", 6),
                (5, "PAGE", 6),
                (5, "NUMPAGES", 6),
            ]
        );
        let files = zip::read(&docx);
        assert!(
            files.iter().any(|(n, _)| n == "word/header1.xml"),
            "longer header group should stay promoted"
        );
        assert!(
            !files.iter().any(|(n, _)| n.contains("footer")),
            "conflicting shorter footer group must not create a footer part"
        );
        let doc_xml = part(&docx, "word/document.xml");
        assert!(
            !doc_xml.contains("<w:pgNumType"),
            "demoted footer must not leave w:pgNumType behind: {doc_xml}"
        );

        // Reverse coverage: footer covers all 6 pages ("Page 1 of 6" .. "Page 6 of 6") while
        // header only covers pages 4..6 ("Page 1" .. "Page 3"). Footer covers more pages, so
        // footer stays promoted and header stays in body.
        let mut rev_specs: Vec<(u32, u32, String)> = Vec::new();
        for i in 0..6 {
            let n = i + 1;
            let mut content = format!(
                "BT /F1 11 Tf 72 680 Td (Reverse coverage body for page {n}.) Tj ET\n\
BT /F1 9 Tf 460 42 Td (Page {n} of 6) Tj ET\n"
            );
            if i >= 3 {
                let sub = i - 2;
                let _ = writeln!(content, "BT /F1 9 Tf 488 758 Td (Page {sub}) Tj ET");
            }
            rev_specs.push((612, 792, content));
        }
        let rev_refs: Vec<(u32, u32, &str)> = rev_specs
            .iter()
            .map(|(w, h, s)| (*w, *h, s.as_str()))
            .collect();
        let rev_pdf = pdf_of(&rev_refs);
        let rev_docx = docx_with_layout(&rev_pdf, &pages, true);
        assert_package_invariants(&rev_docx);

        let rev_files = zip::read(&rev_docx);
        assert!(
            !rev_files.iter().any(|(n, _)| n.contains("header")),
            "conflicting shorter header group must not create a header part"
        );
        assert!(
            rev_files.iter().any(|(n, _)| n == "word/footer1.xml"),
            "longer footer group should stay promoted"
        );
        let rev_fields = assert_readback_accounting(&rev_pdf, &pages, &rev_docx);
        assert_eq!(
            rev_fields,
            vec![
                (0, "PAGE", 1),
                (0, "NUMPAGES", 6),
                (1, "PAGE", 2),
                (1, "NUMPAGES", 6),
                (2, "PAGE", 3),
                (2, "NUMPAGES", 6),
                (3, "PAGE", 4),
                (3, "NUMPAGES", 6),
                (4, "PAGE", 5),
                (4, "NUMPAGES", 6),
                (5, "PAGE", 6),
                (5, "NUMPAGES", 6),
            ]
        );
    }

    #[test]
    fn header_and_footer_page_numbers_with_different_offsets_keep_header_on_tie() {
        // Case B: header has "Page 101".."Page 103" (needs w:start="101") and footer has
        // "1".."3" (needs no w:start on its own). Both cover 3 pages, so the tie keeps the
        // header and demotes the footer back to the body.
        let pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 101) Tj ET\n\
BT /F1 11 Tf 72 680 Td (First offset body.) Tj ET\n\
BT /F1 9 Tf 298 42 Td (1) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 102) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Second offset body.) Tj ET\n\
BT /F1 9 Tf 298 42 Td (2) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 103) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Third offset body.) Tj ET\n\
BT /F1 9 Tf 298 42 Td (3) Tj ET\n",
            ),
        ]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);

        let fields = assert_readback_accounting(&pdf, &[0, 1, 2], &docx);
        assert_eq!(
            fields,
            vec![(0, "PAGE", 101), (1, "PAGE", 102), (2, "PAGE", 103)]
        );
        let files = zip::read(&docx);
        assert!(files.iter().any(|(n, _)| n == "word/header1.xml"));
        assert!(
            !files.iter().any(|(n, _)| n.contains("footer")),
            "conflicting footer on tie must stay in body"
        );
        let doc_xml = part(&docx, "word/document.xml");
        assert!(
            doc_xml.contains("<w:pgNumType w:start=\"101\"/>"),
            "{doc_xml}"
        );

        // Symmetric tie: header has "Page 1".."Page 3" and footer has "Page 101".."Page 103".
        // Header wins on tie, footer is demoted, and no w:pgNumType is emitted.
        let sym_pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 1) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Symmetric first body.) Tj ET\n\
BT /F1 9 Tf 480 42 Td (Page 101) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 2) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Symmetric second body.) Tj ET\n\
BT /F1 9 Tf 480 42 Td (Page 102) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 9 Tf 480 758 Td (Page 3) Tj ET\n\
BT /F1 11 Tf 72 680 Td (Symmetric third body.) Tj ET\n\
BT /F1 9 Tf 480 42 Td (Page 103) Tj ET\n",
            ),
        ]);
        let sym_docx = docx_with_layout(&sym_pdf, &[0, 1, 2], true);
        assert_package_invariants(&sym_docx);
        let sym_files = zip::read(&sym_docx);
        assert!(sym_files.iter().any(|(n, _)| n == "word/header1.xml"));
        assert!(!sym_files.iter().any(|(n, _)| n.contains("footer")));
        let sym_doc = part(&sym_docx, "word/document.xml");
        assert!(!sym_doc.contains("<w:pgNumType"), "{sym_doc}");
        assert!(sym_doc.contains("Page 101"), "{sym_doc}");
        let sym_fields = assert_readback_accounting(&sym_pdf, &[0, 1, 2], &sym_docx);
        assert_eq!(
            sym_fields,
            vec![(0, "PAGE", 1), (1, "PAGE", 2), (2, "PAGE", 3)]
        );
    }

    #[test]
    fn plain_fallback_page_preserves_pg_num_start_for_following_pages() {
        // Case C: page 0 exceeds MAX_TABLE_ROWS so layout::render_page returns None and falls
        // back to render_page_plain, while original page numbers start at 5 ("Page 5".."Page 7").
        // Page 0's plain section must still emit <w:pgNumType w:start="5"/> so pages 1 and 2
        // display 6 and 7 instead of 2 and 3.
        let rows = layout::MAX_TABLE_ROWS + 1;
        let mut p0 = String::from("0.5 w 0 0 0 RG\n");
        let y_top = 700;
        let y_bot = y_top - (rows as i32) * 3;
        for r in 0..=rows {
            let y = y_top - (r as i32) * 3;
            let _ = writeln!(p0, "72 {y} m 272 {y} l S");
        }
        for x in [72, 172, 272] {
            let _ = writeln!(p0, "{x} {y_top} m {x} {y_bot} l S");
        }
        p0.push_str(
            "BT /F1 8 Tf 80 690 Td (Tall table fallback cell) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 5) Tj ET\n",
        );
        let p1 = "BT /F1 11 Tf 72 680 Td (Second page normal body.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 6) Tj ET\n";
        let p2 = "BT /F1 11 Tf 72 680 Td (Third page normal body.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 7) Tj ET\n";

        let pdf = pdf_of(&[(612, 792, &p0), (612, 792, p1), (612, 792, p2)]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
        assert_package_invariants(&docx);

        let doc_xml = part(&docx, "word/document.xml");
        // Confirm page 0 actually fell back to render_page_plain (no table, literal "Page 5" in
        // body, and no footerReference on page 0's sectPr).
        assert!(!doc_xml.contains("<w:tbl>"), "{doc_xml}");
        assert!(doc_xml.contains("Page 5"), "{doc_xml}");
        let first_sect = doc_xml
            .split("<w:sectPr>")
            .nth(1)
            .and_then(|s| s.split("</w:sectPr>").next())
            .expect("first sectPr");
        assert!(
            !first_sect.contains("<w:footerReference"),
            "page 0 should have fallen back to render_page_plain without a footerReference: {first_sect}"
        );
        let fields = assert_readback_accounting(&pdf, &[0, 1, 2], &docx);
        assert_eq!(fields, vec![(1, "PAGE", 6), (2, "PAGE", 7)]);
        assert!(
            first_sect.contains("<w:pgNumType w:start=\"5\"/>"),
            "plain fallback page 0 must emit w:pgNumType w:start=\"5\": {first_sect}"
        );
        // Verify CT_SectPr child order: pgMar comes before pgNumType.
        let pg_mar_pos = first_sect.find("<w:pgMar ").expect("pgMar");
        let pg_num_pos = first_sect.find("<w:pgNumType ").expect("pgNumType");
        assert!(pg_mar_pos < pg_num_pos, "{first_sect}");

        // Text-only mode (keep_layout = false) must never emit w:pgNumType.
        let plain_docx = docx_with_layout(&pdf, &[0, 1, 2], false);
        assert!(!part(&plain_docx, "word/document.xml").contains("<w:pgNumType"));
    }

    #[test]
    fn same_offset_alternating_page_number_groups_are_both_promoted() {
        // Odd exported pages have right-aligned "Page 5", "Page 7"; even exported pages have
        // left-aligned "Page 6", "Page 8". Both share the exact same offset (+5), so both groups
        // must be promoted to PAGE fields.
        let pdf = pdf_of(&[
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Odd page one body.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 5) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Even page two body.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Page 6) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Odd page three body.) Tj ET\n\
BT /F1 9 Tf 488 42 Td (Page 7) Tj ET\n",
            ),
            (
                612,
                792,
                "BT /F1 11 Tf 72 680 Td (Even page four body.) Tj ET\n\
BT /F1 9 Tf 72 42 Td (Page 8) Tj ET\n",
            ),
        ]);
        let docx = docx_with_layout(&pdf, &[0, 1, 2, 3], true);
        assert_package_invariants(&docx);

        let files = zip::read(&docx);
        assert!(files.iter().any(|(n, _)| n == "word/footer1.xml"));
        assert!(files.iter().any(|(n, _)| n == "word/footer2.xml"));
        let doc_xml = part(&docx, "word/document.xml");
        assert_eq!(
            doc_xml.matches("<w:pgNumType w:start=\"5\"/>").count(),
            1,
            "{doc_xml}"
        );
        assert_eq!(doc_xml.matches("<w:pgNumType").count(), 1, "{doc_xml}");
        let fields = assert_readback_accounting(&pdf, &[0, 1, 2, 3], &docx);
        assert_eq!(
            fields,
            vec![
                (0, "PAGE", 5),
                (1, "PAGE", 6),
                (2, "PAGE", 7),
                (3, "PAGE", 8),
            ]
        );
    }

    mod card_c {
        //! Lists, pictures with text beside them and vertical writing (ADR 0041, #879, card C).

        use std::collections::{BTreeMap, BTreeSet};

        use super::*;

        /// A paragraph as Word shows it: the bullet or number it writes itself, and the text.
        #[derive(Debug, PartialEq)]
        struct Shown {
            /// `w:numId` and `w:ilvl`.
            list: Option<(usize, usize)>,
            marker: String,
            text: String,
        }

        /// The value of the first `name="…"` in `xml`.
        fn attribute<'a>(xml: &'a str, name: &str) -> &'a str {
            xml.split(&format!("{name}=\""))
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .unwrap_or_else(|| panic!("no {name} in {xml}"))
        }

        /// `number` in a format of `w:numFmt`, written without a look at how the exporter reads it.
        fn word_number(format: &str, number: usize) -> String {
            let roman = |mut number: usize| {
                let mut text = String::new();
                for (value, letters) in [(10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
                    while number >= value {
                        text.push_str(letters);
                        number -= value;
                    }
                }
                text
            };
            match format {
                "decimal" => number.to_string(),
                "lowerLetter" => char::from(b'`' + number as u8).to_string(),
                "upperLetter" => char::from(b'@' + number as u8).to_string(),
                "lowerRoman" => roman(number),
                "upperRoman" => roman(number).to_uppercase(),
                "taiwaneseCountingThousand" => {
                    let digit = |at: usize| "一二三四五六七八九".chars().nth(at - 1).unwrap();
                    match (number / 10, number % 10) {
                        (0, ones) => digit(ones).to_string(),
                        (1, 0) => "十".to_owned(),
                        (1, ones) => format!("十{}", digit(ones)),
                        (tens, 0) => format!("{}十", digit(tens)),
                        (tens, ones) => format!("{}十{}", digit(tens), digit(ones)),
                    }
                }
                other => panic!("an unknown format: {other}"),
            }
        }

        /// Reads `word/document.xml` and `word/numbering.xml` as Word does: the paragraphs in order, the
        /// items of each list counted from its first number.
        fn shown(docx: &[u8]) -> Vec<Shown> {
            let has_numbering = zip::read(docx)
                .iter()
                .any(|(name, _)| name == "word/numbering.xml");
            let numbering = if has_numbering {
                part(docx, "word/numbering.xml")
            } else {
                String::new()
            };
            let definitions: BTreeMap<&str, Vec<&str>> = numbering
                .split("<w:abstractNum ")
                .skip(1)
                .map(|definition| {
                    let definition = definition.split("</w:abstractNum>").next().unwrap();
                    let levels = definition.split("<w:lvl ").skip(1).collect();
                    (attribute(definition, "w:abstractNumId"), levels)
                })
                .collect();
            let lists: BTreeMap<usize, &str> = numbering
                .split("<w:num ")
                .skip(1)
                .map(|list| {
                    let definition = list.split("<w:abstractNumId ").nth(1).unwrap();
                    (
                        attribute(list, "w:numId").parse().unwrap(),
                        attribute(definition, "w:val"),
                    )
                })
                .collect();

            let mut counted: BTreeMap<usize, usize> = BTreeMap::new();
            let mut levels: BTreeMap<usize, usize> = BTreeMap::new();
            let xml = part(docx, "word/document.xml");
            let texts = paragraphs(&xml);
            let shown = xml
                .split("<w:p>")
                .skip(1)
                .zip(texts)
                .map(|(paragraph, text)| {
                    let paragraph = paragraph.split("</w:p>").next().unwrap();
                    let text = xml_unescape(&text);
                    let Some(properties) = paragraph.split("<w:numPr>").nth(1) else {
                        return Shown {
                            list: None,
                            marker: String::new(),
                            text,
                        };
                    };
                    let level: usize = attribute(properties, "w:val").parse().unwrap();
                    let id: usize =
                        attribute(properties.split("<w:numId ").nth(1).unwrap(), "w:val")
                            .parse()
                            .unwrap();
                    // A list of one level only never starts anew, whatever is between its items.
                    assert_eq!(*levels.entry(id).or_insert(level), level, "list {id}");
                    let definition = definitions[lists[&id]][level];
                    assert_eq!(attribute(definition, "w:ilvl"), level.to_string());
                    let value =
                        |tag: &str| attribute(definition.split(tag).nth(1).unwrap(), "w:val");
                    let count = counted.entry(id).or_insert(0);
                    let number = value("<w:start ").parse::<usize>().unwrap() + *count;
                    *count += 1;
                    let template = xml_unescape(value("<w:lvlText "));
                    let marker = match value("<w:numFmt ") {
                        "bullet" => template,
                        format => template
                            .replace(&format!("%{}", level + 1), &word_number(format, number)),
                    };
                    Shown {
                        list: Some((id, level)),
                        marker,
                        text,
                    }
                })
                .collect();
            assert_eq!(
                lists.keys().collect::<Vec<_>>(),
                counted.keys().collect::<Vec<_>>(),
                "every list is used"
            );
            shown
        }

        /// The bullets and numbers that Word writes, in order: what the text of the document lacks.
        pub(super) fn list_markers(docx: &[u8]) -> Vec<String> {
            shown(docx)
                .into_iter()
                .filter(|paragraph| paragraph.list.is_some())
                .map(|paragraph| paragraph.marker)
                .collect()
        }

        /// The letters of the body in order, the bullets and numbers of lists in their place.
        fn sequence(docx: &[u8]) -> String {
            shown(docx)
                .iter()
                .flat_map(|paragraph| [paragraph.marker.as_str(), paragraph.text.as_str()])
                .flat_map(str::chars)
                .filter(|c| !c.is_whitespace())
                .collect()
        }

        fn has_part(docx: &[u8], name: &str) -> bool {
            zip::read(docx).iter().any(|(file, _)| file == name)
        }

        /// Exports the only page of `pdf` with its layout and checks what holds for every export: the package
        /// is sound, and no letter is lost or there twice.
        fn export(pdf: &[u8]) -> Vec<u8> {
            let docx = docx_with_layout(pdf, &[0], true);
            assert_package_invariants(&docx);
            assert_readback_accounting(pdf, &[0], &docx);
            docx
        }

        fn texts(docx: &[u8]) -> Vec<String> {
            shown(docx)
                .into_iter()
                .map(|paragraph| paragraph.text)
                .collect()
        }

        /// `text` in the font `F{font}` of `size` points at `(x, y)`, from the bottom of the page.
        fn text(font: u8, size: u32, x: u32, y: u32, text: &str) -> String {
            let text = text
                .replace('\\', "\\\\")
                .replace('(', "\\(")
                .replace(')', "\\)")
                // The bullet of the standard encoding.
                .replace('•', "\\267");
            format!("BT /F{font} {size} Tf {x} {y} Td ({text}) Tj ET\n")
        }

        /// A page of 612 by 792 points with `content`.
        fn page(content: &str) -> Vec<u8> {
            pdf_of(&[(612, 792, content)])
        }

        /// A red picture of `width` by `height` points, its lower left corner at `(x, y)`.
        fn picture(x: u32, y: u32, width: u32, height: u32) -> String {
            format!(
                "q {width} 0 0 {height} {x} {y} cm BI /W 1 /H 1 /BPC 8 /CS /RGB /F /AHx ID ff0000> EI Q\n"
            )
        }

        /// A page of 612 by 792 points with Chinese text, as in `chinese_pages`.
        fn chinese_page(content: &str) -> Vec<u8> {
            chinese_pages(&[(612, 792, content)])
        }

        /// Pages with Chinese text: F2 writes it horizontally, F3 vertically; F1 is Helvetica.
        fn chinese_pages(pages: &[(u32, u32, &str)]) -> Vec<u8> {
            let latin = |name: &str| format!("<< /Type /Font /Subtype /Type1 /BaseFont /{name} >>");
            let chinese = |way: char| {
                format!(
                    "<< /Type /Font /Subtype /Type0 /BaseFont /MingLiU /Encoding /UniCNS-UCS2-{way} \
/DescendantFonts [<< /Type /Font /Subtype /CIDFontType0 /BaseFont /MingLiU \
/CIDSystemInfo << /Registry (Adobe) /Ordering (CNS1) /Supplement 0 >> /DW2 [880 -1000] \
/FontDescriptor << /Type /FontDescriptor /FontName /MingLiU /Flags 6 /FontBBox [0 -200 1000 900] \
/ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 880 /StemV 93 >> >>] >>"
                )
            };
            pdf_with_fonts(
                &[
                    latin("Helvetica"),
                    chinese('H'),
                    chinese('V'),
                    latin("Courier"),
                ],
                pages,
            )
        }

        /// Chinese `text` of 18 points in the font `F{font}` at `(x, y)`.
        fn chinese(font: u8, x: u32, y: u32, text: &str) -> String {
            let codes: String = text
                .encode_utf16()
                .map(|code| format!("{code:04X}"))
                .collect();
            format!("BT /F{font} 18 Tf {x} {y} Td <{codes}> Tj ET\n")
        }

        #[test]
        fn the_list_sample_has_a_bulleted_and_a_numbered_list_of_word() {
            let pdf = corpus("benign/docx-list.pdf");
            let docx = export(&pdf);
            let shown = shown(&docx);
            let items: Vec<(usize, &str, &str)> = shown
                .iter()
                .filter_map(|p| Some((p.list?.0, p.marker.as_str(), p.text.as_str())))
                .collect();
            assert_eq!(
                items,
                [
                    (
                        1,
                        "•",
                        "Confirm pdf_worker runs inside AppContainer with zero network access and no \
arbitrary filesystem paths."
                    ),
                    (
                        1,
                        "•",
                        "Ensure DOCX packages strip names, creation timestamps, and generator metadata to \
uphold privacy guarantees."
                    ),
                    (
                        1,
                        "•",
                        "Validate multi-column and table formatting in Microsoft Word."
                    ),
                    (2, "1.", "Open the target PDF document in the viewer."),
                    (
                        2,
                        "2.",
                        "Select pages and choose Word Document (.docx) export."
                    ),
                    (2, "3.", "Inspect the resulting file in Microsoft Word."),
                ]
            );
            let others: Vec<&str> = shown
                .iter()
                .filter(|p| p.list.is_none())
                .map(|p| p.text.as_str())
                .collect();
            assert_eq!(
                others,
                [
                    "Release Readiness Checklist",
                    "Verify the following items before publishing:",
                    "Numbered Steps",
                    "Centered Caption Line",
                    "Dated: 2026-12-25",
                ]
            );
            let xml = part(&docx, "word/document.xml");
            assert!(!xml.contains("<w:tbl>"), "a list is no table");
            assert!(!xml.contains("<w:ind "), "the indents are the list's");
            // The text hangs 16 points from the bullet, which is 16 points from the margin.
            let numbering = part(&docx, "word/numbering.xml");
            assert!(
                numbering.contains("<w:ind w:left=\"640\" w:hanging=\"320\"/>"),
                "{numbering}"
            );
            assert_eq!(numbering.matches("<w:abstractNum ").count(), 2);
            assert_eq!(numbering.matches("<w:lvl ").count(), 18);
        }

        /// A line of 11 points from the left to the right margin of the page.
        const WIDE: &str =
            "This line goes all the way to the right margin of the page, or nearly so, and the";

        /// Lines of 11 points from `(x, y)` down, as close as those of one paragraph.
        fn block(x: u32, y: u32, lines: &[&str]) -> String {
            lines
                .iter()
                .zip(0..)
                .map(|(line, at)| text(1, 11, x, y - 14 * at, line))
                .collect()
        }

        #[test]
        fn paragraphs_without_space_between_them_end_where_a_line_is_short() {
            let wrapped = format!("{WIDE} next one does not.");
            let wrapped = wrapped.as_str();
            for (lines, expected) in [
                (
                    &[WIDE, "next one does not.", WIDE, "next one does not."][..],
                    &[wrapped, wrapped][..],
                ),
                (
                    &["Table 1: prices", WIDE, "next one does not."],
                    &["Table 1: prices", wrapped],
                ),
                (
                    &["Dear Sir,", WIDE, "next one does not.", "Yours,", "John"],
                    &["Dear Sir,", wrapped, "Yours,", "John"],
                ),
                (
                    &[
                        "Present: A. Smith",
                        "Chair: A. Smith",
                        WIDE,
                        "next one does not.",
                    ],
                    &["Present: A. Smith", "Chair: A. Smith", wrapped],
                ),
            ] {
                assert_eq!(texts(&export(&page(&block(72, 700, lines)))), expected);
            }
            // A header wider than the text does not make all lines of it short.
            let narrow = [
                "The lines of this text are not as",
                "wide as the page is. Every one of",
                "It and They begins where the word",
                "Before did not leave it any room.",
            ];
            let content = text(1, 11, 72, 740, WIDE) + &block(72, 700, &narrow);
            assert_eq!(
                texts(&export(&page(&content))),
                [WIDE.to_owned(), narrow.join(" ")]
            );
        }

        #[test]
        fn the_lines_in_a_cell_of_a_table_stay_one_paragraph() {
            let mut table = String::from("0.5 w 0 0 0 RG\n");
            for y in [700, 640, 600] {
                let _ = writeln!(table, "72 {y} m 472 {y} l S");
            }
            for x in [72, 272, 472] {
                let _ = writeln!(table, "{x} 700 m {x} 600 l S");
            }
            table.push_str(&block(
                80,
                684,
                &["A cell with long lines in it", "Short", "End"],
            ));
            table.push_str(&text(1, 11, 280, 684, "Another cell"));
            table.push_str(&text(1, 11, 80, 620, "Below"));
            table.push_str(&text(1, 11, 280, 620, "The last"));
            let docx = export(&page(&table));
            assert!(part(&docx, "word/document.xml").contains("<w:tbl>"));
            assert_eq!(texts(&docx)[0], "A cell with long lines in it Short End");
        }

        #[test]
        fn a_bold_heading_right_under_a_paragraph_is_one_of_its_own() {
            let body = [WIDE, "next one does not."];
            let wrapped = body.join(" ");
            // Under a short last line, and under one that is full.
            for last in ["next one does not.", WIDE] {
                let content = block(72, 700, &[WIDE, last])
                    + &text(2, 11, 72, 672, "Methods")
                    + &block(72, 658, &body);
                assert_eq!(
                    texts(&export(&page(&content))),
                    [
                        format!("{WIDE} {last}"),
                        "Methods".to_owned(),
                        wrapped.clone()
                    ]
                );
            }
        }

        #[test]
        fn a_paragraph_and_an_item_keep_their_narrow_last_line() {
            // Wider than seventy hundredths of the text, and then not.
            let wide = WIDE;
            let content = [
                text(1, 11, 72, 700, wide),
                text(1, 11, 72, 686, "next one does not."),
                text(1, 11, 72, 650, &format!("1. {wide}")),
                text(1, 11, 84, 636, "next one does not."),
                text(1, 11, 72, 616, "2. A short item"),
                text(1, 11, 72, 596, &format!("3. {wide}")),
                text(1, 11, 84, 582, "next one does not."),
            ]
            .concat();
            let docx = export(&page(&content));
            let long = format!("{wide} next one does not.");
            let long = long.as_str();
            assert_eq!(texts(&docx), [long, long, "A short item", long]);
            assert_eq!(list_markers(&docx), ["1.", "2.", "3."]);

            // A rule between two lines still parts them.
            let ruled = [
                text(1, 11, 72, 700, wide),
                "0.5 w 72 696 m 540 696 l S\n".to_owned(),
                text(1, 11, 72, 684, "next one does not."),
            ]
            .concat();
            assert_eq!(texts(&export(&page(&ruled))), [wide, "next one does not."]);
        }

        #[test]
        fn the_part_for_lists_is_in_the_package_only_if_there_is_one() {
            let mentions = |docx: &[u8]| {
                [
                    has_part(docx, "word/numbering.xml"),
                    part(docx, "[Content_Types].xml").contains("/word/numbering.xml"),
                    part(docx, "word/_rels/document.xml.rels").contains("numbering.xml"),
                    part(docx, "word/document.xml").contains("<w:numPr>"),
                ]
            };
            let pdf = corpus("benign/docx-list.pdf");
            assert_eq!(mentions(&docx_with_layout(&pdf, &[0], true)), [true; 4]);
            let plain = docx_with_layout(&pdf, &[0], false);
            assert_eq!(mentions(&plain), [false; 4]);
            assert!(part(&plain, "word/document.xml").contains('•'));
            let none = corpus("benign/docx-not-a-list.pdf");
            assert_eq!(mentions(&docx_with_layout(&none, &[0], true)), [false; 4]);
        }

        #[test]
        fn what_only_looks_like_a_list_keeps_its_numbers_as_text() {
            let docx = export(&corpus("benign/docx-not-a-list.pdf"));
            assert!(list_markers(&docx).is_empty());
            let text = texts(&docx).join("\n");
            for line in [
                "2026. The year the first release was made.",
                "2027. The year the second one is planned for.",
                "3.5 times the usual load",
                "4.5 times the usual load",
                "struck out section 1. The rest of the text stays as it was",
                "- a dash that opens a single line",
                "1. The first point on the agenda",
                "3. The third point on the agenda",
                "7. The seventh point on the agenda",
            ] {
                assert!(text.contains(line), "{line:?} is not in {text:?}");
            }
        }

        #[test]
        fn a_list_in_a_list_is_a_level_deeper_and_the_outer_one_goes_on() {
            let docx = export(&page(
                &[
                    text(1, 11, 72, 700, "1. Open the file"),
                    text(1, 11, 90, 680, "a. from the menu"),
                    text(1, 11, 90, 660, "b. from the folder"),
                    text(1, 11, 72, 640, "2. Choose the pages"),
                    text(1, 11, 72, 620, "3. Save"),
                ]
                .concat(),
            ));
            let items: Vec<_> = shown(&docx)
                .into_iter()
                .map(|p| (p.list.map(|(_, level)| level), p.marker, p.text))
                .collect();
            let item =
                |level, marker: &str, text: &str| (Some(level), marker.to_owned(), text.to_owned());
            assert_eq!(
                items,
                [
                    item(0, "1.", "Open the file"),
                    item(1, "a.", "from the menu"),
                    item(1, "b.", "from the folder"),
                    item(0, "2.", "Choose the pages"),
                    item(0, "3.", "Save"),
                ]
            );
        }

        #[test]
        fn a_list_that_goes_on_on_the_next_page_goes_on_with_its_numbers() {
            let content = |first: u32| {
                (0..3)
                    .map(|at| {
                        text(
                            1,
                            11,
                            72,
                            700 - 20 * at,
                            &format!("{}. An item", first + at),
                        )
                    })
                    .collect::<String>()
            };
            let pdf = pdf_of(&[(612, 792, &content(1)), (612, 792, &content(4))]);
            let docx = docx_with_layout(&pdf, &[0, 1], true);
            assert_package_invariants(&docx);
            assert_readback_accounting(&pdf, &[0, 1], &docx);
            assert_eq!(list_markers(&docx), ["1.", "2.", "3.", "4.", "5.", "6."]);
            // And what is exported in another order shows what each page did.
            let turned = docx_with_layout(&pdf, &[1, 0], true);
            assert_eq!(list_markers(&turned), ["4.", "5.", "6.", "1.", "2.", "3."]);
        }

        #[test]
        fn the_number_of_an_item_looks_as_it_did_on_the_page() {
            let marked = |y: u32, number: &str, rest: &str| {
                format!(
                    "1 0 0 rg {}0 g {}",
                    text(2, 11, 72, y, number),
                    text(1, 11, 92, y, rest)
                )
            };
            let docx = export(&page(
                &[
                    marked(700, "1.", "The first"),
                    marked(680, "2.", "The second"),
                ]
                .concat(),
            ));
            assert_eq!(list_markers(&docx), ["1.", "2."]);
            let numbering = part(&docx, "word/numbering.xml");
            assert!(
                numbering.contains("<w:b/><w:bCs/><w:color w:val=\"FF0000\"/>"),
                "{numbering}"
            );
            let xml = part(&docx, "word/document.xml");
            assert!(!xml.contains("FF0000"), "{xml}");
        }

        #[test]
        fn a_cell_of_a_table_has_lists_too() {
            let mut table = String::from("0.5 w 0 0 0 RG\n");
            for y in [700, 640, 600] {
                let _ = writeln!(table, "72 {y} m 472 {y} l S");
            }
            for x in [72, 272, 472] {
                let _ = writeln!(table, "{x} 700 m {x} 600 l S");
            }
            table.push_str(&text(1, 11, 80, 680, "1. In a cell"));
            table.push_str(&text(1, 11, 80, 660, "2. In the same cell"));
            table.push_str(&text(1, 11, 280, 680, "Another cell"));
            table.push_str(&text(1, 11, 80, 620, "Below"));
            let docx = export(&page(&table));
            assert!(part(&docx, "word/document.xml").contains("<w:tbl>"));
            assert_eq!(list_markers(&docx), ["1.", "2."]);
        }

        #[test]
        fn every_column_of_the_page_has_a_list_of_its_own() {
            let column = |x: u32, first: u32| -> String {
                (0..4)
                    .map(|at| {
                        let number = first + at;
                        let y = 640 - 32 * at;
                        text(
                            1,
                            11,
                            x,
                            y,
                            &format!("{number}. The item has a line that is full"),
                        ) + &text(1, 11, x, y - 14, "and another one below it")
                    })
                    .collect()
            };
            let docx = export(&page(&(column(72, 1) + &column(330, 5))));
            assert!(part(&docx, "word/document.xml").contains("<w:cols w:num=\"2\""));
            assert_eq!(
                list_markers(&docx),
                ["1.", "2.", "3.", "4.", "5.", "6.", "7.", "8."]
            );
            assert_eq!(
                shown(&docx)[4].text,
                "The item has a line that is full and another one below it"
            );
        }

        #[test]
        fn numbers_that_stand_apart_from_their_texts_are_a_list_and_not_a_table() {
            let rows = |numbers: [&str; 4]| -> String {
                let texts = [
                    "Open the file",
                    "Read the pages",
                    "Write the text",
                    "Close it",
                ];
                (0..)
                    .zip(numbers.iter().zip(texts))
                    .map(|(at, (number, what))| {
                        text(1, 11, 72, 640 - 20 * at, number)
                            + &text(1, 11, 108, 640 - 20 * at, what)
                    })
                    .collect()
            };
            let docx = export(&page(&rows(["1.", "2.", "3.", "4."])));
            assert!(!part(&docx, "word/document.xml").contains("<w:tbl>"));
            assert_eq!(list_markers(&docx), ["1.", "2.", "3.", "4."]);
            assert_eq!(texts(&docx)[0], "Open the file");
            // The text begins half an inch from its number, as on the page.
            assert!(part(&docx, "word/numbering.xml").contains(" w:hanging=\"720\"/>"));

            // A column of other numbers is none.
            let docx = export(&page(&rows(["7.", "3.", "9.", "5."])));
            assert!(list_markers(&docx).is_empty());
        }

        #[test]
        fn a_document_has_at_most_so_many_lists_and_the_ones_after_them_are_text() {
            // Twenty-five lists a page, each of two items, clear of where headers and footers are.
            let content: String = (0..50)
                .map(|at| {
                    let number = at % 2 + 1;
                    text(1, 8, 72, 670 - 11 * at, &format!("{number}. An item"))
                })
                .collect();
            let pages = list::MAX_LISTS / 25;
            let specs = vec![(612, 792, content.as_str()); pages + 1];
            let pdf = pdf_of(&specs);
            let all: Vec<u32> = (0..=pages as u32).collect();
            let lists = |docx: &[u8]| part(docx, "word/numbering.xml").matches("<w:num ").count();

            let docx = docx_with_layout(&pdf, &all[..pages], true);
            assert_eq!(lists(&docx), list::MAX_LISTS);
            assert_eq!(list_markers(&docx).len(), 2 * list::MAX_LISTS);

            let docx = docx_with_layout(&pdf, &all, true);
            assert_eq!(lists(&docx), list::MAX_LISTS);
            assert_eq!(list_markers(&docx).len(), 2 * list::MAX_LISTS);
            let shown = shown(&docx);
            assert_eq!(shown.len(), 2 * list::MAX_LISTS + 50);
            assert_eq!(shown.last().unwrap().text, "2. An item");
        }

        /// The anchors of the document, each from its tag to its end.
        fn anchors(docx: &[u8]) -> Vec<String> {
            part(docx, "word/document.xml")
                .split("<wp:anchor ")
                .skip(1)
                .map(|anchor| anchor.split("</wp:anchor>").next().unwrap().to_owned())
                .collect()
        }

        fn inline_pictures(docx: &[u8]) -> usize {
            part(docx, "word/document.xml")
                .matches("<wp:inline ")
                .count()
        }

        #[test]
        fn the_picture_sample_floats_on_the_left_of_its_text() {
            let pdf = corpus("benign/docx-picture-beside-text.pdf");
            let docx = export(&pdf);
            let anchors = anchors(&docx);
            assert_eq!((anchors.len(), inline_pictures(&docx)), (1, 0));
            let anchor = &anchors[0];
            assert!(
                anchor.contains("<wp:wrapSquare wrapText=\"right\"/>"),
                "{anchor}"
            );
            assert!(
                anchor.contains("<wp:extent cx=\"1828800\" cy=\"1828800\"/>"),
                "{anchor}"
            );
            // At the left margin, and 20 points from the text on its right.
            assert!(
        anchor.contains(
            "<wp:positionH relativeFrom=\"margin\"><wp:posOffset>0</wp:posOffset></wp:positionH>"
        ),
        "{anchor}"
    );
            let gap: i64 = attribute(anchor, "distR").parse().unwrap();
            assert!((gap - 20 * 12_700).abs() < 12_700, "{gap}");
            assert!(part(&docx, "word/_rels/document.xml.rels").contains("media/image1.png"));

            assert_eq!(
                texts(&docx),
                [
                    "Figure Beside Paragraph Layout",
                    "This paragraph sits directly to the right of the 144x144 pt figure. Keeping the image \
next to its companion text requires either a floating anchor (wp:anchor with square wrap) or a \
two-column layout band / borderless table row instead of sequential inline blocks.",
                    "Below the figure-and-text row, body content resumes across the full width of the page.",
                ]
            );
            let xml = part(&docx, "word/document.xml");
            let beside = xml.split("<w:p>").nth(2).unwrap();
            assert!(beside.contains("<wp:anchor "), "in the paragraph beside it");
            // What is below begins below the picture.
            assert!(
                beside.contains("<w:br w:type=\"textWrapping\" w:clear=\"all\"/></w:r></w:p>"),
                "{beside}"
            );

            let plain = docx_with_layout(&pdf, &[0], false);
            assert!(self::anchors(&plain).is_empty());
            assert_eq!(inline_pictures(&plain), 1);
        }

        /// How far below the top of its paragraph each picture beside text is, in EMU.
        fn below_paragraph_top(docx: &[u8]) -> Vec<i64> {
            anchors(docx)
                .iter()
                .map(|anchor| {
                    let y = anchor
                        .split("<wp:positionV relativeFrom=\"paragraph\"><wp:posOffset>")
                        .nth(1)
                        .expect("a vertical position from the paragraph");
                    y.split('<').next().unwrap().parse().unwrap()
                })
                .collect()
        }

        #[test]
        fn a_picture_beside_text_does_not_touch_the_paragraph_above() {
            // Word moves the last line above a picture that touches it beside the picture, too.
            assert_eq!(
                below_paragraph_top(&export(&corpus("benign/docx-picture-beside-text.pdf"))),
                [12_700]
            );
            // The top of the picture is above the top of the text, and a few points below it.
            for (top, least, most) in [(730, 1, 1), (706, 2, 8)] {
                for x in [72, 400] {
                    let text_x = if x == 72 { 240 } else { 72 };
                    let docx = export(&page(
                        &[
                            text(1, 16, 72, 750, "A heading above the picture and the text"),
                            picture(x, top - 140, 140, 140),
                            text(1, 11, text_x, 700, "The first line beside the picture and"),
                            text(1, 11, text_x, 686, "the second one, which is the last one."),
                        ]
                        .concat(),
                    ));
                    let below = below_paragraph_top(&docx);
                    assert_eq!(below.len(), 1, "{top} {x}");
                    assert!(
                        (least * 12_700..=most * 12_700).contains(&below[0]),
                        "{top} {x}: {below:?}"
                    );
                }
            }
        }

        #[test]
        fn a_picture_on_the_right_has_its_text_on_the_left() {
            let lines = [
                "The text of this page is on the left of",
                "a picture that is on the right margin.",
            ];
            let docx = export(&page(
                &[
                    picture(400, 620, 140, 100),
                    text(1, 11, 72, 700, lines[0]),
                    text(1, 11, 72, 686, lines[1]),
                    text(
                        1,
                        11,
                        72,
                        580,
                        "And this is a paragraph of its own below the two of them.",
                    ),
                ]
                .concat(),
            ));
            let anchors = anchors(&docx);
            assert_eq!((anchors.len(), inline_pictures(&docx)), (1, 0));
            assert!(anchors[0].contains("wrapText=\"left\""), "{}", anchors[0]);
            let x = anchors[0].split("<wp:posOffset>").nth(1).unwrap();
            let x: i64 = x.split('<').next().unwrap().parse().unwrap();
            assert_eq!(x, 328 * 12_700);
            assert_eq!(texts(&docx)[0], lines.join(" "));
        }

        #[test]
        fn a_divider_line_under_the_text_beside_a_picture_is_not_lost() {
            let docx = export(&page(
                &[
                    picture(72, 600, 100, 100),
                    text(1, 11, 200, 680, "A heading beside the picture"),
                    "0.5 w 200 672 m 540 672 l S\n".to_owned(),
                    text(1, 11, 200, 640, "And the text under the line."),
                ]
                .concat(),
            ));
            assert_eq!(anchors(&docx).len(), 1);
            assert_eq!(
                part(&docx, "word/document.xml").matches("<w:pBdr>").count(),
                1
            );
        }

        #[test]
        fn a_paragraph_that_goes_on_below_the_picture_stays_one() {
            let mut content = picture(72, 650, 140, 70);
            for (at, line) in [
                "The first lines of this paragraph are beside the picture",
                "and it is so long that it does not end where the picture",
                "does. All of its lines beside it begin at the same place",
                "to the right of it, as in a book, and each one is as wide",
                "as the room there is, up to the last one of them, which is",
            ]
            .iter()
            .enumerate()
            {
                content.push_str(&text(1, 11, 224, 708 - 14 * at as u32, line));
            }
            content.push_str(&text(
        1,
        11,
        72,
        638,
        "here. From here on the lines are as wide as the page, and there is more than one of them,",
    ));
            content.push_str(&text(
                1,
                11,
                72,
                624,
                "so that Word is below the picture at the end.",
            ));
            content.push_str(&text(1, 11, 72, 590, "The next paragraph."));
            let docx = export(&page(&content));
            assert_eq!(anchors(&docx).len(), 1);
            let texts = texts(&docx);
            assert_eq!(texts.len(), 2, "{texts:?}");
            assert!(
                texts[0].contains("which is here. From here on"),
                "{texts:?}"
            );
        }

        #[test]
        fn a_paragraph_that_ends_beside_the_picture_is_not_joined_with_the_one_below_it() {
            let beside = [
                "The first lines of this paragraph are beside the picture",
                "and it is so long that it does not end where the picture",
                "does. But it all ends in the last line beside it.",
            ];
            let content = picture(72, 678, 140, 42)
                + &block(224, 708, &beside)
                + &block(72, 666, &[WIDE, "next one does not."]);
            let docx = export(&page(&content));
            assert_eq!(anchors(&docx).len(), 1);
            assert_eq!(
                texts(&docx),
                [beside.join(" "), format!("{WIDE} next one does not.")]
            );
            // Word starts the other one below the picture.
            let document = part(&docx, "word/document.xml");
            let clear = document
                .find("w:clear=\"all\"")
                .expect("a break below the picture");
            assert!(
                clear < document.find("This line goes").unwrap(),
                "{document}"
            );
        }

        #[test]
        fn a_paragraph_around_a_picture_with_a_wide_gap_is_not_cut() {
            // The picture is on the right, 60 points from the text.
            let full = format!("{WIDE} words end here");
            let beside = [
                "The first lines of this paragraph are beside a picture,",
                "I may say, and it is so long that it goes on below it: all",
                "I know is that the lines are as wide as the room there is",
            ];
            let content = picture(400, 678, 140, 42)
                + &block(72, 708, &beside)
                + &block(72, 666, &[&full, "next one does not."]);
            let docx = export(&page(&content));
            assert_eq!(anchors(&docx).len(), 1);
            assert_eq!(
                texts(&docx),
                [format!("{} {full} next one does not.", beside.join(" "))]
            );
        }

        #[test]
        fn text_beside_a_drawing_is_not_cut_line_by_line() {
            // Two lines beside a box with a line across it, which stays out of the export.
            let content = "1 w 400 692 140 28 re S 400 692 m 540 720 l S\n".to_owned()
                + &block(
                    72,
                    708,
                    &[
                        "The first line of this paragraph is beside a drawing, which as",
                        "Some may say is a box, and this one is beside it too, as is its end:",
                    ],
                )
                + &block(
                    72,
                    680,
                    &[&format!("{WIDE} words end here"), "next one does not."],
                );
            let texts = texts(&export(&page(&content)));
            assert_eq!(texts.len(), 1, "{texts:?}");
        }

        #[test]
        fn a_paragraph_around_a_picture_that_sticks_out_of_the_text_is_not_cut() {
            // The text below the picture ends at 451 points, the picture at 540.
            let beside = [
                "The first lines of this paragraph are beside a picture,",
                "I may say, and it is so long that it goes on below it: all",
                "I know is that the lines are as wide as the room there is",
            ];
            // A paragraph of its own, whose end is as far from the picture as before.
            let first = "Dear Sir or Madam of the office,";
            let content = picture(360, 678, 180, 56)
                + &text(1, 11, 72, 722, first)
                + &block(72, 708, &beside)
                + &block(72, 666, &[WIDE, WIDE, "next one does not."]);
            let docx = export(&page(&content));
            assert_eq!(anchors(&docx).len(), 1);
            assert_eq!(
                texts(&docx),
                [
                    first.to_owned(),
                    format!("{} {WIDE} {WIDE} next one does not.", beside.join(" "))
                ]
            );
        }

        #[test]
        fn a_picture_on_a_page_of_any_size_is_at_a_place_word_can_read() {
            // Word reads the place as a 32-bit number, 12,700 to the point.
            let content = picture(400_000, 500_000, 100_000, 100_000)
                + &text(1, 5_000, 520_000, 550_000, "Beside the huge picture")
                + &text(1, 5_000, 100, 900_000, "Text left");
            let docx = export(&pdf_of(&[(1_000_000, 1_000_000, &content)]));
            let anchors = anchors(&docx);
            assert_eq!(anchors.len(), 1);
            let places: Vec<&str> = anchors[0]
                .split("<wp:posOffset>")
                .skip(1)
                .map(|place| place.split('<').next().unwrap())
                .collect();
            assert_eq!(places.len(), 2);
            for place in places {
                assert!(place.parse::<i32>().is_ok(), "{place}");
            }
            assert_eq!([emu(f32::MAX), emu(0.0)], [27_273_042_316_900, 1]);
        }

        #[test]
        fn a_picture_whose_text_is_not_sure_stays_in_a_paragraph_of_its_own() {
            let beside = |x: u32, y: u32| text(1, 11, x, y, "Some text on the page");
            for (what, content) in [
                (
                    "no text beside it",
                    picture(72, 600, 144, 100) + &beside(72, 560),
                ),
                (
                    "text on both sides",
                    picture(240, 600, 100, 100) + &beside(72, 650) + &beside(400, 650),
                ),
                (
                    "text on the picture",
                    picture(72, 600, 300, 100) + &beside(200, 650),
                ),
                (
                    "too little room for the text",
                    picture(72, 600, 420, 100) + &text(1, 11, 500, 650, "Text") + &beside(72, 560),
                ),
                ("an icon", picture(72, 645, 20, 20) + &beside(110, 650)),
                (
                    "two pictures at one height",
                    picture(72, 600, 100, 100) + &picture(180, 600, 100, 100) + &beside(320, 650),
                ),
            ] {
                let docx = export(&page(&content));
                assert!(anchors(&docx).is_empty(), "{what}");
                assert_eq!(
                    inline_pictures(&docx),
                    content.matches(" BI ").count(),
                    "{what}"
                );
            }
        }

        #[test]
        fn a_picture_in_one_column_does_not_float_beside_the_other_one() {
            let mut content = picture(72, 540, 210, 90);
            for at in 0..12 {
                content.push_str(&text(
                    1,
                    10,
                    320,
                    720 - 16 * at,
                    "The right column has lines all along it.",
                ));
            }
            for at in 0..5 {
                content.push_str(&text(
                    1,
                    10,
                    72,
                    720 - 16 * at,
                    "The left column has some above it.",
                ));
            }
            let docx = export(&page(&content));
            assert!(anchors(&docx).is_empty());
            assert_eq!(inline_pictures(&docx), 1);
        }

        #[test]
        fn a_page_with_more_pictures_than_may_float_has_none_that_does() {
            let content = |count: usize| {
                (0..count as u32)
                    .map(|at| {
                        picture(72, 740 - 42 * at, 30, 30)
                            + &text(
                                1,
                                11,
                                120,
                                750 - 42 * at,
                                &format!("Text beside picture {at}"),
                            )
                    })
                    .collect::<String>()
            };
            let limit = layout::MAX_FLOATING_PICTURES;
            let docx = export(&page(&content(limit)));
            assert_eq!((anchors(&docx).len(), inline_pictures(&docx)), (limit, 0));
            let ids: BTreeSet<_> = anchors(&docx)
                .iter()
                .map(|anchor| attribute(anchor, " id").to_owned())
                .collect();
            assert_eq!(ids.len(), limit, "every picture has a number of its own");
            let docx = export(&page(&content(limit + 1)));
            assert_eq!(
                (anchors(&docx).len(), inline_pictures(&docx)),
                (0, limit + 1)
            );
        }

        #[test]
        fn the_vertical_sample_is_three_whole_paragraphs() {
            let docx = export(&corpus("benign/docx-vertical-zh.pdf"));
            // Word needs a paragraph after a table.
            assert_eq!(
                texts(&docx),
                ["中文直書一頁", "直書中文排版測試", "從右到左直行閱讀", ""]
            );
        }

        #[test]
        fn a_vertical_paragraph_goes_on_in_the_next_column_on_the_left() {
            let docx = export(&chinese_page(
                &[
                    chinese(3, 500, 700, "天地玄黃宇宙洪荒日月"),
                    // This column is not full: the paragraph ends here.
                    chinese(3, 470, 700, "盈昃辰宿"),
                    chinese(3, 440, 700, "寒來暑往秋收冬藏閏餘"),
                    // This one begins lower: a new paragraph.
                    chinese(3, 410, 664, "律呂調陽雲騰致雨"),
                ]
                .concat(),
            ));
            assert_eq!(
                texts(&docx),
                [
                    "天地玄黃宇宙洪荒日月盈昃辰宿",
                    "寒來暑往秋收冬藏閏餘",
                    "律呂調陽雲騰致雨",
                ]
            );
        }

        #[test]
        fn a_vertical_line_is_not_cut_where_a_picture_begins() {
            let docx = export(&chinese_page(
                &[
                    picture(72, 560, 100, 80),
                    chinese(3, 500, 700, "天地玄黃宇宙洪荒日月"),
                ]
                .concat(),
            ));
            let texts = texts(&docx);
            assert!(
                texts.contains(&"天地玄黃宇宙洪荒日月".to_owned()),
                "{texts:?}"
            );
            assert!(anchors(&docx).is_empty());
        }

        #[test]
        fn horizontal_text_around_vertical_writing_is_read_by_its_height() {
            let docx = export(&chinese_page(
                &[
                    chinese(3, 500, 700, "天地玄黃宇宙洪荒"),
                    chinese(3, 440, 700, "日月盈昃辰宿列張"),
                    text(1, 11, 72, 500, "Below the columns"),
                    chinese(2, 72, 730, "千字文"),
                ]
                .concat(),
            ));
            assert_eq!(
                texts(&docx),
                [
                    "千字文",
                    "天地玄黃宇宙洪荒",
                    "日月盈昃辰宿列張",
                    "Below the columns",
                ]
            );
        }

        #[test]
        fn a_number_upright_in_a_vertical_line_stays_in_its_place() {
            let docx = export(&chinese_page(
                &[
                    chinese(3, 500, 700, "民國"),
                    text(1, 16, 491, 648, "15"),
                    chinese(3, 500, 644, "年出版"),
                    chinese(3, 440, 700, "作者不詳"),
                ]
                .concat(),
            ));
            assert_eq!(texts(&docx), ["民國15年出版", "作者不詳"]);
        }

        #[test]
        fn letters_put_one_under_another_are_a_vertical_line_but_a_column_of_a_table_is_not() {
            let stack = |x: u32, letters: &str| {
                letters
                    .chars()
                    .zip(0..)
                    .map(|(letter, at)| chinese(2, x, 700 - 20 * at, &letter.to_string()))
                    .collect::<String>()
            };
            let docx = export(&chinese_page(
                &(stack(300, "天地玄黃") + &stack(240, "宇宙洪荒")),
            ));
            assert_eq!(texts(&docx), ["天地玄黃", "宇宙洪荒"]);

            // The same letters, each with a text of its own beside it.
            let mut rows = stack(72, "甲乙丙丁");
            for at in 0..4 {
                rows.push_str(&text(
                    1,
                    11,
                    140,
                    700 - 20 * at,
                    &format!("The text of row {at}"),
                ));
            }
            let docx = export(&chinese_page(&rows));
            assert_eq!(
                sequence(&docx),
                "甲Thetextofrow0乙Thetextofrow1丙Thetextofrow2丁Thetextofrow3"
            );
        }

        #[test]
        fn a_column_of_single_letters_in_a_table_is_no_vertical_line() {
            // The rows are as close as the letters of vertical writing.
            let table = |columns: &[u32], rows: &[&[&str]]| -> String {
                let mut content = String::new();
                for (row, y) in rows.iter().zip((0..).map(|at| 700 - 22 * at)) {
                    for (cell, &x) in row.iter().zip(columns) {
                        content.push_str(&if cell.is_ascii() {
                            text(1, 18, x, y, cell)
                        } else {
                            chinese(2, x, y, cell)
                        });
                    }
                }
                content
            };
            for (columns, rows) in [
                (
                    &[72, 180, 290][..],
                    &[
                        &["姓名", "性別", "成績"][..],
                        &["李明", "男", "95"],
                        &["王芳", "女", "88"],
                        &["張偉", "男", "76"],
                        &["陳靜", "女", "91"],
                    ][..],
                ),
                (
                    &[72, 180, 290],
                    &[
                        &["王", "男", "30"],
                        &["李", "女", "25"],
                        &["張", "男", "41"],
                        &["陳", "女", "52"],
                    ],
                ),
                (
                    &[72, 140, 230, 300],
                    &[
                        &["1", "甲", "6", "丁"],
                        &["2", "乙", "7", "丙"],
                        &["3", "丙", "8", "乙"],
                        &["4", "丁", "9", "甲"],
                    ],
                ),
                // Two of them beside each other, as close as vertical lines may be.
                (
                    &[72, 140, 210],
                    &[
                        &["男", "甲", "第一組"],
                        &["女", "乙", "第二組"],
                        &["男", "丙", "第三組"],
                        &["女", "丁", "第四組"],
                    ],
                ),
            ] {
                let docx = export(&chinese_page(&table(columns, rows)));
                assert!(
                    part(&docx, "word/document.xml").contains("<w:tbl>"),
                    "{rows:?}"
                );
                let mut cells = texts(&docx);
                cells.retain(|cell| !cell.is_empty());
                assert_eq!(cells, rows.concat());
            }

            // Nothing but such letters, each column far from the next one.
            let grid = table(
                &[72, 172, 272],
                &[
                    &["是", "甲", "一"],
                    &["否", "乙", "二"],
                    &["是", "丙", "三"],
                ],
            );
            assert_eq!(
                sequence(&export(&chinese_page(&grid))),
                "是甲一否乙二是丙三"
            );
        }

        #[test]
        fn every_document_of_the_corpus_keeps_its_letters_and_their_order() {
            // The text alone has these in another way.
            const REORDERED: &[&str] = &[
                // Text drawn over other text, which MuPDF reads otherwise when it collects the styles.
                "alt-text-nested-forms.pdf",
                "alt-text-shared-form.pdf",
                // What repeats on every page is in a header or footer, not in the body.
                "docx-header-footer-zh.pdf",
                "docx-header-footer.pdf",
                "docx-mixed-orientation.pdf",
                "docx-vertical-pages-zh.pdf",
                // Text over other text again.
                "recognised-text-layer.pdf",
            ];
            let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/corpus/benign");
            let mut names: Vec<String> = std::fs::read_dir(folder)
                .expect("the corpus")
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .filter(|name| name.ends_with(".pdf"))
                .collect();
            names.sort();
            let (mut exported, mut reordered) = (0, Vec::new());
            for name in &names {
                let pdf = corpus(&format!("benign/{name}"));
                // The ones with a password are not opened without it.
                let Ok(doc) = PdfDocument::from_bytes(&pdf) else {
                    continue;
                };
                let pages: Vec<u32> = (0..doc.page_count().expect("pages")).collect();
                let mut docx = Vec::new();
                doc.docx(&pages, true, &mut docx)
                    .unwrap_or_else(|error| panic!("{name}: {error:?}"));
                exported += 1;
                assert_readback_accounting(&pdf, &pages, &docx);
                if sequence(&docx) != sequence(&docx_with_layout(&pdf, &pages, false)) {
                    reordered.push(name.as_str());
                }
            }
            assert!(exported >= 60, "{exported} of {}", names.len());
            assert_eq!(reordered, REORDERED);
        }

        mod vertical_writing {
            //! Vertical writing that is vertical in Word, too (#949).

            use super::*;

            /// `text` of `size` points written vertically, its first letter centred at `x` and with its top at
            /// `y` from the bottom of the page, the letters `closer` points together than they are high.
            fn standing(size: u32, x: u32, y: u32, closer: u32, text: &str) -> String {
                let codes: String = text
                    .encode_utf16()
                    .map(|code| format!("{code:04X}"))
                    .collect();
                format!("BT /F3 {size} Tf {closer} Tc {x} {y} Td <{codes}> Tj ET\n")
            }

            /// Lines of `per_line` letters from `x` to the left, `pitch` points from one another, the first one
            /// `indent` letters lower. Where the next line would be.
            fn lines(
                (size, pitch): (u32, u32),
                (mut x, y): (u32, u32),
                (per_line, indent): (usize, usize),
                text: &str,
                out: &mut String,
            ) -> u32 {
                let letters: Vec<char> = text.chars().collect();
                let (mut from, mut lower) = (0, indent);
                while from < letters.len() {
                    let to = (from + per_line - lower).min(letters.len());
                    let line: String = letters[from..to].iter().collect();
                    out.push_str(&standing(size, x, y - lower as u32 * size, 0, &line));
                    x -= pitch;
                    (from, lower) = (to, 0);
                }
                x
            }

            /// `count` Chinese letters without a mark.
            fn letters(count: usize) -> String {
                "天地玄黃宇宙洪荒日月盈昃辰宿列張寒來暑往秋收冬藏閏餘成歲律呂調陽雲騰致雨露結為霜"
                    .chars()
                    .cycle()
                    .take(count)
                    .collect()
            }

            /// The number in the first `name="…"` of `xml`; 0 without one.
            fn number(xml: &str, name: &str) -> f64 {
                xml.split(&format!("{name}=\""))
                    .nth(1)
                    .and_then(|rest| rest.split('"').next())
                    .map_or(0.0, |value| value.parse().expect("a number"))
            }

            /// The rows of `document.xml` that have a cell of vertical text.
            fn vertical_rows(xml: &str) -> Vec<&str> {
                xml.split("<w:tr>")
                    .skip(1)
                    .map(|row| row.split("</w:tr>").next().unwrap())
                    .filter(|row| row.contains("<w:textDirection w:val=\"tbRlV\"/>"))
                    .collect()
            }

            fn vertical_cells(row: &str) -> impl Iterator<Item = &str> {
                row.split("<w:tc>")
                    .skip(1)
                    .filter(|cell| cell.contains("<w:textDirection w:val=\"tbRlV\"/>"))
            }

            /// How many lines Word sets `text` in: letters of `size` points in lines of `room` points, the first
            /// one `first` points shorter, with a quarter of a letter between Chinese and Latin letters if
            /// `spaced`. As Arial Bold is wide, words are whole unless they are longer than a
            /// line, no mark that closes begins a line and none that opens ends one. Written without a look at
            /// how the exporter estimates it.
            fn word_lines(text: &str, size: f64, room: f64, first: f64, spaced: bool) -> usize {
                let width = |c: char| {
                    size * match c {
                        'W' => 0.944,
                        'M' | 'm' | '%' => 0.889,
                        '@' => 1.015,
                        'A'..='Z' | 'w' => 0.778,
                        ' ' => 0.278,
                        '<'..='>' | '+' => 0.675,
                        '!'..='~' => 0.611,
                        _ => 1.0,
                    }
                };
                let closes = |c: char| "，。、；：？！」』）…—".contains(c);
                let opens = |c: char| "「『（".contains(c);
                // What stays together.
                let mut pieces: Vec<String> = Vec::new();
                for c in text.chars() {
                    let glued = pieces.last().is_some_and(|piece| {
                        let last = piece.chars().last().unwrap();
                        closes(c)
                            || opens(last)
                            || (c.is_ascii_graphic() && last.is_ascii_graphic())
                    });
                    if glued {
                        pieces.last_mut().unwrap().push(c);
                    } else {
                        pieces.push(c.to_string());
                    }
                }
                // The room Word adds at the `n`th letter of the text.
                let letters: Vec<char> = text.chars().collect();
                let latin = |c: char| c.is_ascii_alphanumeric();
                let chinese = |c: char| c.is_alphabetic() && !c.is_ascii();
                let added = |n: usize| match letters[..=n] {
                    [.., a, b]
                        if spaced && ((latin(a) && chinese(b)) || (chinese(a) && latin(b))) =>
                    {
                        size / 4.0
                    }
                    _ => 0.0,
                };
                let mut n = 0;
                let (mut count, mut at) = (1, first);
                for piece in pieces {
                    let long = piece
                        .chars()
                        .map(|c| {
                            n += 1;
                            width(c) + added(n - 1)
                        })
                        .sum::<f64>();
                    if at + long > room + 0.01 && at > 0.0 && piece != " " {
                        count += 1;
                        at = 0.0;
                    }
                    if long <= room {
                        at += long;
                        continue;
                    }
                    for c in piece.chars() {
                        if at + width(c) > room + 0.01 {
                            count += 1;
                            at = 0.0;
                        }
                        at += width(c);
                    }
                }
                count
            }

            /// The column of the table that `cell`, a part of `row`, begins at.
            fn column_of(row: &str, cell: &str) -> usize {
                let at = cell.as_ptr() as usize - row.as_ptr() as usize;
                row[..at]
                    .split("<w:tc>")
                    .skip(1)
                    .filter(|before| !before.is_empty())
                    .map(|before| number(before, "w:gridSpan w:val").max(1.0) as usize)
                    .sum()
            }

            /// Checks that Word shows every letter of the vertical text in cells: it hides the lines a cell has
            /// no room for. The number of such cells.
            fn assert_all_in_sight(xml: &str) -> usize {
                let mut cells = 0;
                for (row, below) in xml.split("<w:tbl>").skip(1).flat_map(|table| {
                    let rows = vertical_rows(table);
                    let below = |at: usize| rows[at + 1..].to_vec();
                    (0..rows.len())
                        .map(|at| (rows[at], below(at)))
                        .collect::<Vec<_>>()
                }) {
                    let height_of = |row: &str| {
                        let height = number(row, "w:trHeight w:val") / 20.0;
                        assert!(height > 0.0, "a row with vertical text has a height: {row}");
                        height
                    };
                    for cell in vertical_cells(row) {
                        if cell.contains("<w:vMerge/>") {
                            continue;
                        }
                        cells += 1;
                        let mut height = height_of(row);
                        if cell.contains("<w:vMerge w:val=\"restart\"/>") {
                            // The rows it goes on in; none may begin another page.
                            let column = column_of(row, cell);
                            let mut kept = row;
                            for row in below.iter().take_while(|row| {
                                vertical_cells(row).any(|cell| {
                                    cell.contains("<w:vMerge/>") && column_of(row, cell) == column
                                })
                            }) {
                                height += height_of(row);
                                for cell in kept.split("<w:tc>").skip(1) {
                                    assert!(cell.contains("<w:keepNext/>"), "{cell}");
                                }
                                kept = row;
                            }
                        }
                        // The cells of a table with borders have margins.
                        let margins =
                            if xml.contains("<w:insideV") || cell.contains("<w:left w:val") {
                                (10.0, 6.0)
                            } else {
                                (0.0, 0.0)
                            };
                        let width = number(cell, "w:tcW w:w") / 20.0 - margins.0;
                        let height = height - margins.1;
                        let needed: f64 = cell
                            .split("<w:p>")
                            .skip(1)
                            .zip(paragraphs(cell))
                            .map(|(paragraph, text)| {
                                assert!(paragraph.contains("w:lineRule=\"exact\""), "{paragraph}");
                                let size = paragraph
                                    .split("<w:sz w:val=\"")
                                    .skip(1)
                                    .map(|rest| {
                                        rest.split('"').next().unwrap().parse::<f64>().unwrap()
                                            / 2.0
                                    })
                                    .fold(0.0, f64::max);
                                let left = number(paragraph, "w:left") / 20.0;
                                let first = number(paragraph, "w:firstLine") / 20.0;
                                let spaced = !(paragraph.contains("<w:autoSpaceDE w:val=\"0\"/>")
                                    && paragraph.contains("<w:autoSpaceDN w:val=\"0\"/>"));
                                let text = xml_unescape(&text);
                                let lines = word_lines(&text, size, height - left, first, spaced);
                                let pitch = number(paragraph, "w:line") / 20.0;
                                assert!(pitch >= size * 1.14, "the letters are cut: {paragraph}");
                                lines as f64 * pitch + number(paragraph, "w:before") / 20.0
                            })
                            .sum();
                        assert!(needed <= width, "{needed} points in {width}: {cell}");
                    }
                }
                cells
            }

            /// Checks that Word needs no second page: `document.xml` is one page of paragraphs and tables
            /// of vertical text.
            fn assert_on_one_page(xml: &str) {
                let [.., top, bottom] = margins(xml);
                let height = number(xml.split("<w:pgSz").nth(1).unwrap(), "w:h") / 20.0;
                let mut needed: f64 = vertical_rows(xml)
                    .iter()
                    .map(|row| number(row, "w:trHeight w:val") / 20.0)
                    .sum();
                let outside = xml.split("<w:tbl>").enumerate().map(|(n, part)| match n {
                    0 => part,
                    _ => part.split("</w:tbl>").nth(1).unwrap(),
                });
                for paragraph in outside.flat_map(|part| part.split("<w:p>").skip(1)) {
                    needed += (number(paragraph, "w:before") + number(paragraph, "w:after")) / 20.0;
                    needed += match number(paragraph, "w:line") {
                        // Microsoft JhengHei has the highest lines of the Chinese fonts of Windows.
                        0.0 => number(paragraph, "w:sz w:val").max(20.0) / 2.0 * 1.33,
                        exactly => exactly / 20.0,
                    };
                }
                assert!(needed <= height - top - bottom, "{needed}: {xml}");
            }

            /// The margins of the first section: left, right, above and below, in points.
            fn margins(xml: &str) -> [f64; 4] {
                let margins = xml.split("<w:pgMar").nth(1).expect("margins");
                ["w:left", "w:right", "w:top", "w:bottom"].map(|side| number(margins, side) / 20.0)
            }

            #[test]
            fn vertical_lines_under_a_title_stand_in_a_cell_where_they_are_on_the_page() {
                let docx = export(&corpus("benign/docx-vertical-zh.pdf"));
                let xml = part(&docx, "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 1);
                // The title is before the table and the page itself is horizontal.
                let (before, table) = xml.split_once("<w:tbl>").expect("a table");
                assert!(before.contains("中文直書一頁"), "{before}");
                let section = xml.split("<w:sectPr>").nth(1).unwrap();
                assert!(!section.contains("textDirection"), "{section}");
                // `tbRl` would lay the letters of a cell on their side.
                assert!(!xml.contains("\"tbRl\""), "{xml}");
                assert!(!table.contains("w:val=\"single\""), "no borders: {table}");

                // The lines are at 480 and 430 points, both written from the middle of their letters.
                let [left, ..] = margins(&xml);
                let edge = left
                    + number(table, "w:tblInd w:w") / 20.0
                    + number(table, "w:tblW w:w") / 20.0;
                let mut at = edge;
                let centers: Vec<f64> = table
                    .split("<w:p>")
                    .skip(1)
                    .take(2)
                    .map(|paragraph| {
                        let pitch = number(paragraph, "w:line") / 20.0;
                        at -= number(paragraph, "w:before") / 20.0 + pitch;
                        at + pitch / 2.0
                    })
                    .collect();
                for (center, on_page) in centers.iter().zip([480.0, 430.0]) {
                    assert!((center - on_page).abs() < 1.0, "{centers:?}");
                }
            }

            #[test]
            fn a_page_of_nothing_but_vertical_lines_is_a_section_of_vertical_writing() {
                let page = |number: usize| {
                    let mut content = String::new();
                    let x = lines((14, 24), (520, 720), (42, 2), &letters(100), &mut content);
                    // This paragraph begins after a line without text.
                    lines((14, 24), (x - 24, 720), (42, 2), &letters(60), &mut content);
                    content + &text(1, 10, 300, 30, &format!("- {number} -"))
                };
                let pages = [page(1), page(2), page(3)];
                let pages: Vec<_> = pages.iter().map(|page| (612, 792, page.as_str())).collect();
                let pdf = chinese_pages(&pages);
                let docx = docx_with_layout(&pdf, &[0, 1, 2], true);
                assert_package_invariants(&docx);
                assert_readback_accounting(&pdf, &[0, 1, 2], &docx);

                let xml = part(&docx, "word/document.xml");
                assert!(!xml.contains("<w:tbl>"), "{xml}");
                let sections: Vec<&str> = xml.split("<w:sectPr>").skip(1).collect();
                assert_eq!(sections.len(), 3);
                for section in sections {
                    assert!(
                        section.contains("<w:textDirection w:val=\"tbRl\"/></w:sectPr>"),
                        "{section}"
                    );
                    assert!(section.contains("<w:footerReference"), "{section}");
                }
                // The lines are as long as on the page and begin where they do there.
                let [left, right, top, bottom] = margins(&xml);
                assert!((top - 72.0).abs() < 1.0, "{top}");
                assert!((612.0 - right - 12.0 - 520.0).abs() < 1.0, "{right}");
                let length = 792.0 - top - bottom;
                assert!((42.2 * 14.0..43.0 * 14.0).contains(&length), "{length}");
                assert!(left >= 14.0, "{left}");
                let first = xml.split("<w:p>").nth(1).unwrap();
                assert!(
                    first.contains("w:line=\"480\" w:lineRule=\"exact\""),
                    "{first}"
                );
                assert!(first.contains("w:firstLine=\"560\""), "{first}");
                let second = xml.split("<w:p>").nth(2).unwrap();
                assert_eq!(number(second, "w:before"), 480.0, "{second}");
            }

            #[test]
            fn the_signature_at_the_foot_of_a_vertical_letter_stays_there() {
                let mut content = String::new();
                let x = lines((16, 28), (520, 700), (38, 2), &letters(80), &mut content);
                content.push_str(&standing(16, x - 28, 350, 0, "敬上"));
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                let signature = xml.split("<w:p>").last().unwrap();
                assert!(signature.contains("敬上"), "{signature}");
                assert_eq!(number(signature, "w:left"), 7000.0, "{signature}");
                assert_eq!(number(signature, "w:firstLine"), 0.0, "{signature}");
            }

            #[test]
            fn rows_of_vertical_lines_above_one_another_are_tables_apart() {
                let mut content = String::new();
                lines((12, 20), (530, 690), (22, 2), &letters(70), &mut content);
                lines((12, 20), (530, 390), (22, 2), &letters(80), &mut content);
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 2);
                let between = xml.split("</w:tbl>").nth(1).unwrap();
                let between = between.split("<w:tbl>").next().unwrap();
                assert!(between.contains("<w:p>"), "two tables would be one: {xml}");
                // 36 points, less than a line of text.
                assert!(number(between, "w:before") >= 400.0, "{between}");
            }

            #[test]
            fn a_row_of_vertical_lines_beside_a_picture_is_not_torn_apart() {
                let mut content = picture(72, 420, 200, 150);
                // The last line is short: its middle is above the picture, that of the others is not.
                let text = letters(40 * 3 + 5);
                lines((12, 20), (530, 690), (40, 0), &text, &mut content);
                let docx = export(&chinese_page(&content));
                let xml = part(&docx, "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 1);
                assert!(texts(&docx).contains(&text), "{:?}", texts(&docx));
            }

            #[test]
            fn vertical_text_in_a_cell_of_a_table_is_vertical_there() {
                // The first column is `width` points wide.
                let table = |width: u32| {
                    let mut content = String::from("1 w\n");
                    for y in [700, 500, 300] {
                        content.push_str(&format!("72 {y} m 540 {y} l S\n"));
                    }
                    for x in [72, 72 + width, 540] {
                        content.push_str(&format!("{x} 700 m {x} 300 l S\n"));
                    }
                    let middle = 72 + width / 2;
                    content.push_str(&standing(14, middle, 660, 0, "申請人基本資料"));
                    content.push_str(&standing(14, middle, 460, 0, "審查意見"));
                    content.push_str(&chinese(2, 140, 660, "姓名"));
                    content.push_str(&chinese(2, 140, 460, "同意"));
                    let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                    assert_eq!(xml.matches("<w:tbl>").count(), 1, "{xml}");
                    xml
                };
                // The narrow one has just enough room if the line is no higher than it must be.
                for width in [58, 28] {
                    let xml = table(width);
                    assert_eq!(assert_all_in_sight(&xml), 2);
                    for row in vertical_rows(&xml) {
                        assert_eq!(row.matches("<w:tc>").count(), 2, "{row}");
                        assert_eq!(vertical_cells(row).count(), 1, "{row}");
                    }
                }
                assert!(!table(24).contains("textDirection"));
            }

            /// `rows` above one another with lines at `columns`, and `inside` of them.
            fn grid(rows: &[u32], columns: &[u32], inside: &str) -> String {
                let (x0, x1) = (columns[0], columns[columns.len() - 1]);
                let (y1, y0) = (rows[0], rows[rows.len() - 1]);
                let mut content = String::from("1 w\n");
                for y in rows {
                    content.push_str(&format!("{x0} {y} m {x1} {y} l S\n"));
                }
                for x in columns {
                    content.push_str(&format!("{x} {y1} m {x} {y0} l S\n"));
                }
                content + inside
            }

            #[test]
            fn a_label_with_numbers_is_whole_in_its_narrow_column() {
                // The letters are closer on the page: Word has no room there for more than them.
                let label = standing(14, 86, 680, 2, "申請日期1月5日至2月3日");
                let inside = label + &chinese(2, 120, 670, "姓名") + &chinese(2, 120, 470, "同意");
                let content = grid(&[700, 500, 300], &[72, 100, 540], &inside);
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 1);
            }

            #[test]
            fn tables_with_vertical_text_above_one_another_stay_apart() {
                let table = |rows: &[u32], standing: &str| {
                    let name = chinese(2, 140, rows[0] - 40, "姓名");
                    let next = chinese(2, 140, rows[1] - 40, "同意");
                    grid(
                        rows,
                        &[72, 130, 540],
                        &(standing.to_owned() + &name + &next),
                    )
                };
                let xml = |upper: &str| {
                    let lower = table(&[480, 390, 300], "");
                    let content = table(&[700, 600, 500], upper) + &lower;
                    part(&export(&chinese_page(&content)), "word/document.xml")
                };
                // Word would make one table of the two and its columns narrower.
                let vertical = xml(&standing(14, 101, 690, 0, "基本資料"));
                assert_eq!(assert_all_in_sight(&vertical), 1);
                assert_eq!(vertical.matches("<w:tbl>").count(), 2);
                assert!(!vertical.contains("</w:tbl><w:tbl>"), "{vertical}");
                // Two without any do too, 20 points from each other as on the page (#951).
                let horizontal = xml("");
                assert_eq!(horizontal.matches("<w:tbl>").count(), 2);
                let (_, between) = horizontal.split_once("</w:tbl>").expect("a table");
                assert!(
                    between.starts_with(
                        "<w:p><w:pPr><w:autoSpaceDE w:val=\"0\"/><w:autoSpaceDN w:val=\"0\"/>\
<w:spacing w:before=\"400\" w:after=\"0\" w:line=\"20\" w:lineRule=\"exact\"/></w:pPr></w:p><w:tbl>"
                    ),
                    "{between}"
                );

                // The room between the two is not there for the lines below them.
                let table = |rows: [u32; 3]| {
                    let labels = [rows[0], rows[1]].map(|y| standing(14, 101, y - 8, 0, "資料"));
                    grid(&rows, &[72, 130, 540], &labels.concat())
                };
                let tables = table([770, 730, 690]) + &table([630, 590, 550]);
                let mut standing_pages = 0;
                for count in 12..=30 {
                    let mut content = tables.clone();
                    for line in 0..count {
                        content.push_str(&standing(14, 530 - 15 * line, 530, 6, &letters(40)));
                    }
                    let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                    if assert_all_in_sight(&xml) > 4 {
                        assert_on_one_page(&xml);
                        standing_pages += 1;
                    }
                }
                assert!((3..19).contains(&standing_pages), "{standing_pages}");
            }

            /// A form whose first column, 48 points wide, is one cell with `label` over the rows
            /// between `rows`; the others have a name each.
            fn form(rows: &[u32], label: &str) -> String {
                let (top, foot) = (rows[0], rows[rows.len() - 1]);
                let mut content =
                    format!("1 w\n72 {top} m 540 {top} l S\n72 {foot} m 540 {foot} l S\n");
                for y in &rows[1..rows.len() - 1] {
                    content.push_str(&format!("120 {y} m 540 {y} l S\n"));
                }
                for x in [72, 120, 540] {
                    content.push_str(&format!("{x} {top} m {x} {foot} l S\n"));
                }
                for (y, name) in rows
                    .iter()
                    .zip(["姓名", "地址", "電話"].iter().cycle())
                    .take(rows.len() - 1)
                {
                    content.push_str(&chinese(2, 140, y - 22, name));
                }
                content + label
            }

            fn heights(xml: &str) -> Vec<f64> {
                vertical_rows(xml)
                    .iter()
                    .map(|row| number(row, "w:trHeight w:val") / 20.0)
                    .collect()
            }

            #[test]
            fn vertical_text_in_a_cell_over_more_than_one_row_is_vertical_there() {
                let label = standing(14, 96, 690, 0, "申請人基本資料");
                let xml = part(
                    &export(&chinese_page(&form(&[700, 660, 610, 560], &label))),
                    "word/document.xml",
                );
                assert_eq!(assert_all_in_sight(&xml), 1);
                // As high as on the page; the cell goes over all of them, and they stay together.
                assert_eq!(heights(&xml), [40.0, 50.0, 50.0]);
                assert_eq!(xml.matches("<w:vMerge w:val=\"restart\"/>").count(), 1);
                assert_eq!(xml.matches("<w:vMerge/>").count(), 2);
                assert_eq!(xml.matches("<w:cantSplit/>").count(), 3);
                assert_eq!(xml.matches("<w:keepNext/>").count(), 4, "{xml}");
            }

            #[test]
            fn rows_that_are_too_low_for_a_merged_vertical_cell_become_higher() {
                // 11 letters close together in 154 points, which Word needs more for in one line.
                let label = standing(14, 86, 692, 2, "申請人及代理人基本資料");
                let mut content = form(&[700, 660, 610, 560], &label);
                // A narrow column: there is room for one line only.
                content = content.replace("120 ", "100 ");
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 1);
                let heights = heights(&xml);
                assert!(heights.iter().sum::<f64>() > 150.0, "{heights:?}");
                // In proportion to the page.
                assert!((heights[1] / heights[0] - 1.25).abs() < 0.01, "{heights:?}");
            }

            #[test]
            fn merged_vertical_cells_that_do_not_fit_on_a_page_together_stay_horizontal() {
                let label = |y: u32| standing(14, 96, y, 0, "申請人基本資料");
                let xml = |rows: &[u32]| {
                    let content = form(rows, &label(rows[0] - 10));
                    part(&export(&chinese_page(&content)), "word/document.xml")
                };
                assert_eq!(assert_all_in_sight(&xml(&[740, 500, 250, 110])), 1);
                let over = xml(&[784, 500, 250, 6]);
                assert!(
                    over.contains("w:vMerge") && !over.contains("textDirection"),
                    "{over}"
                );
                assert!(!over.contains("keepNext"), "{over}");
            }

            /// A form with two columns of merged cells, 60 points wide each, and one of names.
            fn form_with_two(rows: &[u32], first: &str, second: &str) -> String {
                let (top, foot) = (rows[0], rows[rows.len() - 1]);
                let mut content =
                    format!("1 w\n72 {top} m 540 {top} l S\n72 {foot} m 540 {foot} l S\n");
                for y in &rows[1..rows.len() - 1] {
                    content.push_str(&format!("192 {y} m 540 {y} l S\n"));
                }
                for x in [72, 132, 192, 540] {
                    content.push_str(&format!("{x} {top} m {x} {foot} l S\n"));
                }
                for y in &rows[..rows.len() - 1] {
                    content.push_str(&chinese(2, 210, y - 22, "姓名"));
                }
                content + first + second
            }

            #[test]
            fn merged_vertical_cells_beside_one_another_are_all_vertical() {
                let xml = |rows: &[u32], first: &str, second: &str| {
                    let content = form_with_two(rows, first, second);
                    part(&export(&chinese_page(&content)), "word/document.xml")
                };
                // Three paragraphs, which would be higher than the page if they were horizontal.
                let label = standing(14, 102, 690, 0, "申請人基本資料");
                let paragraphs: String = [172, 156, 140]
                    .iter()
                    .map(|x| standing(14, *x, 690, 1, &letters(18)))
                    .collect();
                let three = xml(&[700, 600, 500, 400], &label, &paragraphs);
                assert_eq!(assert_all_in_sight(&three), 2, "{three}");
                // Two labels nearly as high as the page.
                let long = |x: u32| standing(14, x, 720, 0, &letters(38));
                let two = xml(&[740, 550, 360, 170], &long(102), &long(162));
                assert_eq!(assert_all_in_sight(&two), 2, "{two}");
                assert_on_one_page(&two);
                // Lines too close together for Word stay horizontal and are higher than the page so:
                // the label cannot keep the rows on one page then.
                let close: String = [46, 20, 46, 20, 46]
                    .iter()
                    .zip([180, 169, 158, 147, 136])
                    .map(|(count, x)| standing(10, x, 690, 1, &letters(*count)))
                    .collect();
                let refused = xml(&[700, 520, 340, 160], &label, &close);
                assert!(!refused.contains("textDirection"), "{refused}");
                assert!(!refused.contains("keepNext"), "{refused}");
            }

            #[test]
            fn vertical_text_in_a_cell_higher_than_the_page_stays_horizontal() {
                let xml = |letters_down: usize| {
                    let inside = standing(14, 101, 768, 0, &letters(letters_down))
                        + &chinese(2, 140, 740, "姓名")
                        + &chinese(2, 140, 17, "同意");
                    let content = grid(&[775, 30, 12], &[72, 130, 540], &inside);
                    part(&export(&chinese_page(&content)), "word/document.xml")
                };
                assert_eq!(assert_all_in_sight(&xml(40)), 1);
                assert!(!xml(52).contains("textDirection"), "{}", xml(52));
            }

            #[test]
            fn two_paragraphs_in_a_narrow_cell_are_closer_together_there() {
                let inside = standing(14, 128, 690, 0, "申請人")
                    + &standing(14, 88, 690, 0, "基本資料")
                    + &chinese(2, 180, 670, "姓名")
                    + &chinese(2, 180, 470, "同意");
                let content = grid(&[700, 500, 300], &[72, 140, 540], &inside);
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                assert_eq!(assert_all_in_sight(&xml), 1);
            }

            #[test]
            fn marks_that_word_keeps_together_do_not_hide_the_last_lines() {
                // Lines as they are on the page, from the right edge to the left one: a line of `per_line`
                // letters holds fewer where three or four of them may not be parted.
                let mut standing_pages = 0;
                for (text, per_line) in [
                    ("「好。」「走。」「來。」「去。」", 14),
                    (
                        "「來了！」「誰？」「我。」他說：「走吧。」我又問：「去哪裡？」",
                        20,
                    ),
                    ("（甲）、（乙）、（丙）、（丁）、", 18),
                    ("好吧……真的？！——", 11),
                    ("一……二……三……四……五……", 5),
                    ("咚——咚——答——", 5),
                    ("依第3條第1項及第5條第2項規定，於2月1日至3月1日申請。", 24),
                ] {
                    for count in 18..=26 {
                        let all: String = text.chars().cycle().take(per_line * count - 2).collect();
                        let mut content = chinese(2, 72, 750, "標題");
                        let x = 40 + 20 * (count as u32 - 1);
                        lines((12, 20), (x, 690), (per_line, 0), &all, &mut content);
                        let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                        standing_pages += assert_all_in_sight(&xml);
                        assert!(xml.matches("<w:tbl>").count() <= 1);
                        if xml.contains("<w:tbl>") {
                            assert_on_one_page(&xml);
                        }
                    }
                }
                assert!(standing_pages >= 40, "{standing_pages}");
            }

            #[test]
            fn a_row_that_needs_the_rest_of_the_page_does_not_go_to_the_next_one() {
                // Letters half as high as in Word, so that the lines there go on below the ones on the
                // page. The title is as far above them as it may be.
                let title = chinese(2, 72, 750, "大事記");
                let mut standing_pages = 0;
                for above in [title.as_str(), "1 w 72 700 m 540 700 l S\n"] {
                    for count in 26..=44 {
                        let mut content = above.to_owned();
                        for line in 0..count {
                            content.push_str(&standing(14, 590 - 13 * line, 690, 6, &letters(40)));
                        }
                        let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                        let cells = assert_all_in_sight(&xml);
                        if cells > 0 {
                            assert_on_one_page(&xml);
                        }
                        standing_pages += cells;
                    }
                }
                // Of 38; the others do not fit.
                assert!((20..38).contains(&standing_pages), "{standing_pages}");
            }

            #[test]
            fn the_margins_of_a_vertical_page_leave_room_for_its_lines() {
                let page = |x: u32, y: u32, per_line: usize, count: usize| {
                    let mut content = String::new();
                    let text = letters(per_line * count);
                    lines((14, 24), (x, y), (per_line, 0), &text, &mut content);
                    let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                    assert!(xml.contains("<w:textDirection w:val=\"tbRl\"/>"), "{xml}");
                    let [left, right, top, bottom] = margins(&xml);
                    for margin in [left, right, top, bottom] {
                        assert!(margin >= 14.0, "{xml}");
                    }
                    // Of what is on the page.
                    let height = (per_line as f64 * 14.0).min(792.0 - 28.0);
                    assert!(792.0 - top - bottom >= height, "{top} {bottom}");
                    let width = 24.0 * (count as f64 + 1.0);
                    assert!(612.0 - left - right >= width, "{left} {right}");
                    [left, right, top, bottom]
                };
                // The first lines are above the page; one letter at its edge; the lower half; the left.
                page(500, 1200, 40, 3);
                page(500, 791, 2, 3);
                let [_, _, top, _] = page(500, 260, 12, 4);
                assert!((top - 532.0).abs() < 1.0, "{top}");
                let [_, right, ..] = page(200, 700, 40, 4);
                assert!((612.0 - right - 212.0).abs() < 1.0, "{right}");
            }

            #[test]
            fn letters_a_little_larger_in_word_than_on_the_page_fill_lines_as_long() {
                // 10.3 points, which are 10.5 in Word.
                let mut content = String::new();
                for (n, line) in [letters(40), letters(40), letters(9)].iter().enumerate() {
                    let line = standing(10, 500 - 18 * n as u32, 700, 0, line);
                    content.push_str(&line.replace("/F3 10 Tf", "/F3 10.3 Tf"));
                }
                let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                assert!(xml.contains("<w:sz w:val=\"21\"/>"), "{xml}");
                let [.., top, bottom] = margins(&xml);
                let length = 792.0 - top - bottom;
                assert!((40.0 * 10.5..41.0 * 10.5).contains(&length), "{length}");
            }

            #[test]
            fn vertical_lines_without_enough_room_stay_horizontal() {
                let page = |x: u32, count: usize| {
                    let mut content = text(1, 11, 20, 775, "A title");
                    lines(
                        (12, 15),
                        (x, 755),
                        (60, 0),
                        &letters(60 * count - 1),
                        &mut content,
                    );
                    part(&export(&chinese_page(&content)), "word/document.xml")
                };
                // Lines over the whole page, from edge to edge.
                let full = page(600, 39);
                assert_eq!(vertical_rows(&full).len(), 0, "{full}");
                assert!(!full.contains("textDirection"), "{full}");
                // Half as many are no problem.
                assert_eq!(assert_all_in_sight(&page(600, 20)), 1);
            }

            #[test]
            fn a_page_larger_than_any_in_word_stays_horizontal() {
                let export = |width: u32| {
                    let mut content = String::new();
                    lines((14, 24), (520, 720), (42, 2), &letters(100), &mut content);
                    let pdf = chinese_pages(&[(width, 792, &content)]);
                    part(&docx_with_layout(&pdf, &[0], true), "word/document.xml")
                };
                assert!(export(1584).contains("textDirection"));
                assert!(!export(1600).contains("textDirection"));
            }

            #[test]
            fn text_only_has_no_vertical_writing() {
                let pdf = corpus("benign/docx-vertical-zh.pdf");
                let xml = part(&docx_with_layout(&pdf, &[0], false), "word/document.xml");
                assert!(!xml.contains("textDirection"), "{xml}");
                assert!(!xml.contains("<w:tbl>"), "{xml}");
            }

            #[test]
            fn word_has_room_for_every_letter_of_a_vertical_row() {
                // A fixed row of numbers: every run checks the same pages.
                let mut state = 0x9E37_79B9_u32;
                let mut random = move |from: u32, to: u32| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    from + state % (to - from)
                };
                let words = [
                    "WWWWMMMM",
                    "MAXIMUM",
                    "word",
                    "2026",
                    "Microsoft",
                    "@@",
                    "a",
                ];
                let (mut vertical, mut horizontal) = (0, 0);
                for page in 0..120 {
                    let mut content = text(1, 11, 72, 750, "A title");
                    // Every other page is full of text from edge to edge, every third one has only long words.
                    let (dense, long_words) = (page % 2 == 0, page % 3 == 0);
                    let size = random(8, 28);
                    let pitch = size * random(110, if dense { 130 } else { 210 }) / 100 + 1;
                    let highest = 640 / size;
                    let per_line = random(if dense { highest - 2 } else { 4 }, highest) as usize;
                    let mut x = if dense { 590 } else { random(300, 590) };
                    for _ in 0..if dense { 40 } else { random(1, 6) } {
                        let mut text = String::new();
                        let count = random(3, 5 * per_line as u32) as usize;
                        while text.chars().count() < count {
                            match random(0, 16) {
                                _ if long_words => {
                                    let letter = ['W', 'M', 'e'][random(0, 3) as usize];
                                    text.extend((0..random(5, 16)).map(|_| letter));
                                    text.push(' ');
                                }
                                0 => text.push_str(words[random(0, words.len() as u32) as usize]),
                                1 => text.push('，'),
                                2 => text.push_str("「宇宙」"),
                                3 => text.push_str("——"),
                                4 => text.push_str("「好。」「誰？！」"),
                                5 => text.push_str(&format!(
                                    "{}月{}日",
                                    random(1, 13),
                                    random(1, 31)
                                )),
                                6 => text.push_str("（甲）、"),
                                _ => text.push_str(&letters(random(1, 9) as usize)),
                            }
                        }
                        // Fonts are narrower on the page than in Word: letters closer than Word sets them.
                        let closer = if long_words { size / 2 } else { 0 };
                        let letters: Vec<char> = text.chars().collect();
                        let per_line = if long_words { 2 * per_line } else { per_line };
                        for line in letters.chunks(per_line) {
                            if x <= size {
                                break;
                            }
                            let line: String = line.iter().collect();
                            content.push_str(&standing(size, x, 700, closer, &line));
                            x = x.saturating_sub(pitch);
                        }
                        x = x.saturating_sub(random(0, 2) * pitch);
                    }
                    let xml = part(&export(&chinese_page(&content)), "word/document.xml");
                    match std::panic::catch_unwind(|| assert_all_in_sight(&xml)) {
                        Ok(0) => horizontal += 1,
                        Ok(_) => vertical += 1,
                        Err(_) => panic!("page {page}: {content}"),
                    }
                }
                // Both ways out were taken.
                assert!(vertical >= 60 && horizontal >= 3, "{vertical} {horizontal}");
            }
        }
    }
}
