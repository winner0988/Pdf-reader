//! Reads and formats page labels (/PageLabels, B5-07, PDF 1.7 §12.4.2).
//!
//! Page labels associate 0-based page indices with human-readable labels (e.g. roman numerals
//! for front matter, decimal starting at 1 for body text, or custom prefixes).
//!
//! The `/PageLabels` tree is untrusted input from the file. To protect against malicious trees,
//! we traverse the number tree iteratively using an explicit stack, record visited indirect object
//! numbers to prevent cycles, and strictly enforce limits on tree depth ([`MAX_PAGE_LABEL_DEPTH`]),
//! total visited nodes ([`MAX_PAGE_LABEL_NODES`]), and total `/Kids` and `/Nums` items ([`MAX_PAGE_LABEL_ITEMS`]).
//! Bounding the total item budget accounts for trees where multiple nodes reference or share large arrays.
//! When bounds are exceeded or when the structure is malformed, reading safely falls back to physical
//! page numbers (`None`) rather than failing open or crashing.

use std::collections::HashSet;

use ipc_contract::limits::{
    MAX_PAGE_LABEL_BYTES, MAX_PAGE_LABEL_DEPTH, MAX_PAGE_LABEL_ITEMS, MAX_PAGE_LABEL_NODES,
};
use ipc_contract::text::{clean_page_label, page_label};
use ipc_contract::types::PageLabelStyle;
use mupdf::pdf::{PdfDocument, PdfObject};

use super::EngineError;

#[derive(Debug, Clone)]
struct LabelRule {
    style: PageLabelStyle,
    prefix: String,
    st: u64,
}

/// A label dictionary of the tree: the page it starts at, what it says, and itself.
type Entry = (u32, LabelRule, PdfObject);

/// The label dictionaries of a tree in the order of their pages.
#[derive(Default)]
struct Entries {
    list: Vec<Entry>,
    /// There are some that no page has: the first of two that start at the same page, and those
    /// that start past the last page. MuPDF leaves them behind when their pages are deleted or
    /// moved away.
    unused: bool,
    /// Something in the tree breaks the rules and was passed over: other readers may show other
    /// labels than these.
    passed_over: bool,
}

/// Safely walks `/PageLabels` and returns formatted labels for all `page_count` pages.
///
/// Returns `Ok(None)` if `/PageLabels` is absent, malformed, exceeds tree bounds, or if every
/// formatted label is identical to the 1-based physical page number.
pub(crate) fn read_page_labels(
    root: &PdfObject,
    page_count: usize,
) -> Result<Option<Vec<String>>, EngineError> {
    if !root.is_dict()? || page_count == 0 {
        return Ok(None);
    }
    let Some(Entries { list: entries, .. }) = read_entries(root, page_count)? else {
        return Ok(None);
    };

    if entries.is_empty() {
        return Ok(None);
    }

    // Format label for every page in 0..page_count
    let mut labels = Vec::with_capacity(page_count);
    let mut rule_idx = 0usize;

    for p in 0..page_count {
        let p_u32 = p as u32;
        // Advance rule if the next rule starts at or before page p
        while rule_idx + 1 < entries.len() && entries[rule_idx + 1].0 <= p_u32 {
            rule_idx += 1;
        }

        let label = if entries[rule_idx].0 <= p_u32 {
            let (start_page, ref rule, _) = entries[rule_idx];
            let offset = (p_u32 - start_page) as u64;
            format_page_label(rule, offset)
        } else {
            // If the first rule starts after page p, fallback to default decimal 1-based page number
            (p + 1).to_string()
        };

        labels.push(label);
    }

    // If every label equals its physical 1-based page number, report no custom labels
    let all_equal_physical = labels
        .iter()
        .enumerate()
        .all(|(i, l)| l == &(i + 1).to_string());
    if all_equal_physical {
        return Ok(None);
    }

    Ok(Some(labels))
}

/// The label dictionaries of the tree at `root`, without those that break the rules; `None` if
/// the tree exceeds the bounds of this module.
fn read_entries(root: &PdfObject, page_count: usize) -> Result<Option<Entries>, EngineError> {
    let mut visited_indirect = HashSet::new();
    let mut total_nodes = 0usize;
    let mut total_items = 0usize;
    let mut entries = Entries::default();
    let mut last_key = 0u32;
    let mut stack = vec![(root.clone(), 0usize)];

    while let Some((node, depth)) = stack.pop() {
        total_nodes = total_nodes.saturating_add(1);
        if total_nodes > MAX_PAGE_LABEL_NODES || depth > MAX_PAGE_LABEL_DEPTH {
            return Ok(None);
        }

        if let Ok(num) = node.as_indirect()
            && num > 0
            && !visited_indirect.insert(num)
        {
            continue;
        }

        if !node.is_dict()? {
            entries.passed_over = true;
            continue;
        }

        let mut lists = 0;
        for key in ["Kids", "Nums"] {
            if let Ok(Some(value)) = node.get_dict(key)
                && !value.is_null()?
            {
                let list = value.is_array()?;
                entries.passed_over |= !list;
                lists += usize::from(list && value.len()? > 0);
            }
        }
        // A node has one of them: which comes first is anyone's guess.
        entries.passed_over |= lists > 1;

        // Check for intermediate node (/Kids)
        if let Ok(Some(kids)) = node.get_dict("Kids")
            && kids.is_array()?
        {
            if let Ok(num) = kids.as_indirect()
                && num > 0
                && !visited_indirect.insert(num)
            {
                // Already visited this indirect array
            } else {
                let len = kids.len()?;
                if len > MAX_PAGE_LABEL_ITEMS.saturating_sub(total_items) {
                    return Ok(None);
                }
                total_items += len;

                // Push in reverse order so leftmost child is visited first
                for i in (0..len).rev() {
                    let Some(kid) = kids.get_array(i32::try_from(i).unwrap_or(i32::MAX))? else {
                        continue;
                    };
                    if let Ok(num) = kid.as_indirect()
                        && num > 0
                        && visited_indirect.contains(&num)
                    {
                        continue;
                    }
                    stack.push((kid, depth + 1));
                }
            }
        }

        // Check for leaf node (/Nums)
        if let Ok(Some(nums)) = node.get_dict("Nums")
            && nums.is_array()?
        {
            if let Ok(num) = nums.as_indirect()
                && num > 0
                && !visited_indirect.insert(num)
            {
                // Already visited this indirect array
            } else {
                let len = nums.len()?;
                if len > MAX_PAGE_LABEL_ITEMS.saturating_sub(total_items) {
                    return Ok(None);
                }
                total_items += len;

                let pair_count = len / 2;
                entries.passed_over |= !len.is_multiple_of(2);
                for i in 0..pair_count {
                    let key_idx = i32::try_from(2 * i).unwrap_or(i32::MAX);
                    let val_idx = i32::try_from(2 * i + 1).unwrap_or(i32::MAX);

                    let pair = (nums.get_array(key_idx)?, nums.get_array(val_idx)?);
                    let (Some(key_obj), Some(val_obj)) = pair else {
                        entries.passed_over = true;
                        continue;
                    };

                    // Key must be an integer and not negative, the value a dictionary
                    let key = match (key_obj.is_int(), key_obj.as_int(), val_obj.is_dict()) {
                        (Ok(true), Ok(key), Ok(true)) => u32::try_from(key).ok(),
                        _ => None,
                    };
                    let Some(key) = key else {
                        entries.passed_over = true;
                        continue;
                    };
                    // Keys must be ascending, those past the last page as well
                    entries.passed_over |= key < last_key;
                    last_key = key;
                    // About no page of the document (any more)
                    if key as usize >= page_count {
                        entries.unused = true;
                        continue;
                    }

                    // Of two that are equal the last counts, as in MuPDF
                    match entries.list.last() {
                        Some(&(last, ..)) if key < last => continue,
                        Some(&(last, ..)) if key == last => {
                            entries.unused = true;
                            entries.list.pop();
                        }
                        _ => {}
                    }
                    let rule = parse_label_dict(&val_obj);
                    entries.list.push((key, rule, val_obj));
                }
            }
        }
    }

    Ok(Some(entries))
}

/// Gives the `count` pages from `first` on labels of their own in the catalog's `/PageLabels`
/// (#1007); the other pages keep theirs. The tree is written anew as one array, with the label
/// dictionaries it had. The caller has checked the tree (`PdfDocument::check_page_labels`) and
/// that the pages are in the document.
pub(crate) fn set_page_labels(
    doc: &PdfDocument,
    page_count: u32,
    first: u32,
    count: u32,
    (style, prefix, start): (PageLabelStyle, &str, u32),
) -> Result<(), EngineError> {
    let root = match doc.catalog()?.get_dict("PageLabels")? {
        Some(root) if !root.is_null()? => Some(root),
        _ => None,
    };
    let entries = match &root {
        // A tree this module does not read to its end, or had to guess at: labels would be lost.
        Some(root) => sound_entries(root, page_count)?.ok_or(EngineError::CorruptedPageLabels)?,
        None => Entries::default(),
    }
    .list;
    let next = first + count;
    let mut labels: Vec<(u32, PdfObject)> = Vec::with_capacity(entries.len() + 3);
    // Pages before the first dictionary are plain numbers, which a tree has to say itself.
    if entries.first().is_none_or(|entry| entry.0 > 0) && first > 0 {
        labels.push((0, label_dict(doc, PageLabelStyle::Decimal, None, 1)?));
    }
    labels.extend(
        entries
            .iter()
            .filter(|entry| entry.0 < first)
            .map(|entry| (entry.0, entry.2.clone())),
    );
    let prefix = (!prefix.is_empty())
        .then(|| doc.new_string(prefix))
        .transpose()?;
    labels.push((first, label_dict(doc, style, prefix, u64::from(start))?));
    // The pages after them go on as before, with a dictionary that starts at the first of them.
    if next < page_count && !entries.iter().any(|entry| entry.0 == next) {
        let goes_on = match entries.iter().rfind(|entry| entry.0 < next) {
            Some((from, rule, object)) => label_dict(
                doc,
                rule.style,
                object.get_dict("P")?,
                rule.st.saturating_add(u64::from(next - from)),
            )?,
            None => label_dict(doc, PageLabelStyle::Decimal, None, u64::from(next) + 1)?,
        };
        labels.push((next, goes_on));
    }
    labels.extend(
        entries
            .iter()
            .filter(|entry| entry.0 >= next)
            .map(|entry| (entry.0, entry.2.clone())),
    );

    write_tree(doc, labels)
}

/// The labels while pages are put in, taken out or moved (#1007). MuPDF shifts the sections, but
/// - makes labels up in a document without any when a page is put first;
/// - keeps the section of pages that are gone where the next one starts, or past the last page,
///   where another reader may take it for a page's, and a page put there later gets it;
/// - does not shift the first section for a page in front of it.
///
/// A tree with anything wrong is left to MuPDF as it is.
pub(crate) enum Adjusted {
    /// The document has no labels, and gets none.
    Without,
    /// It has some.
    With,
    /// It has some from a later page on. Those before have a section for now, this object: the
    /// numbers they have without one.
    From(i32),
}

impl Adjusted {
    /// Gets the labels ready. The document has `page_count` pages.
    pub(crate) fn before(doc: &mut PdfDocument, page_count: u32) -> Result<Self, EngineError> {
        let Some(root) = doc.catalog()?.get_dict("PageLabels")? else {
            return Ok(Self::Without);
        };
        if root.is_null()? {
            return Ok(Self::Without);
        }
        let Some(entries) = sound_entries(&root, page_count)? else {
            return Ok(Self::With);
        };
        let Some(&(first, ..)) = entries.list.first() else {
            doc.catalog()?.dict_delete("PageLabels")?;
            return Ok(Self::Without);
        };
        if first > 0 {
            let numbers = label_dict(doc, PageLabelStyle::Decimal, None, 1)?;
            let numbers = doc.add_object(&numbers)?;
            let object = numbers.as_indirect()?;
            let mut labels = without_rules(entries.list);
            labels.insert(0, (0, numbers));
            write_tree(doc, labels)?;
            return Ok(Self::From(object));
        }
        if entries.unused {
            write_tree(doc, without_rules(entries.list))?;
        }
        Ok(Self::With)
    }

    /// Puts right what MuPDF made of them. The document has `page_count` pages now.
    pub(crate) fn after(self, doc: &PdfDocument, page_count: u32) -> Result<(), EngineError> {
        let Some(root) = doc.catalog()?.get_dict("PageLabels")? else {
            return Ok(());
        };
        if let Self::Without = self {
            doc.catalog()?.dict_delete("PageLabels")?;
            return Ok(());
        }
        let Some(mut entries) = sound_entries(&root, page_count)? else {
            return Ok(());
        };
        if let Self::From(object) = self {
            // With what MuPDF put before it for a new first page.
            let ours = |entry: &Entry| entry.2.as_indirect().is_ok_and(|number| number == object);
            if let Some(at) = entries.list.iter().position(ours) {
                entries.list.drain(..=at);
                entries.unused = true;
            }
        }
        if entries.list.is_empty() {
            doc.catalog()?.dict_delete("PageLabels")?;
        } else if entries.unused {
            write_tree(doc, without_rules(entries.list))?;
        }
        Ok(())
    }
}

/// The sections of the tree `root`; None when it has anything wrong, or is not read to its end.
fn sound_entries(root: &PdfObject, page_count: u32) -> Result<Option<Entries>, EngineError> {
    Ok(read_entries(root, page_count as usize)?.filter(|entries| !entries.passed_over))
}

fn without_rules(list: Vec<Entry>) -> Vec<(u32, PdfObject)> {
    let parts = list.into_iter();
    parts.map(|(page, _, dict)| (page, dict)).collect()
}

/// Makes `labels` (first page, label dictionary) the document's page labels, as one array.
fn write_tree(doc: &PdfDocument, labels: Vec<(u32, PdfObject)>) -> Result<(), EngineError> {
    let mut nums = doc.new_array()?;
    for (page, dict) in labels {
        nums.array_push(PdfObject::new_int(
            i32::try_from(page).map_err(|_| EngineError::CorruptedPageLabels)?,
        )?)?;
        nums.array_push(dict)?;
    }
    let mut tree = doc.new_dict()?;
    tree.dict_put("Nums", nums)?;
    doc.catalog()?.dict_put("PageLabels", tree)?;
    Ok(())
}

/// A page label dictionary (PDF 1.7, table 159) counting from `start`.
fn label_dict(
    doc: &PdfDocument,
    style: PageLabelStyle,
    prefix: Option<PdfObject>,
    start: u64,
) -> Result<PdfObject, EngineError> {
    let mut dict = doc.new_dict()?;
    let name = match style {
        PageLabelStyle::Decimal => Some("D"),
        PageLabelStyle::UpperRoman => Some("R"),
        PageLabelStyle::LowerRoman => Some("r"),
        PageLabelStyle::UpperAlpha => Some("A"),
        PageLabelStyle::LowerAlpha => Some("a"),
        PageLabelStyle::None => None,
    };
    if let Some(name) = name {
        dict.dict_put("S", PdfObject::new_name(name)?)?;
    }
    if let Some(prefix) = prefix {
        dict.dict_put("P", prefix)?;
    }
    if start != 1 {
        // A number past what a PDF reader keeps: no page of such a file has a label to preserve.
        let start = i32::try_from(start).map_err(|_| EngineError::CorruptedPageLabels)?;
        dict.dict_put("St", PdfObject::new_int(start)?)?;
    }
    Ok(dict)
}

fn parse_label_dict(dict: &PdfObject) -> LabelRule {
    let style = match name_of(dict, "S").as_deref() {
        Some(b"D") => PageLabelStyle::Decimal,
        Some(b"R") => PageLabelStyle::UpperRoman,
        Some(b"r") => PageLabelStyle::LowerRoman,
        Some(b"A") => PageLabelStyle::UpperAlpha,
        Some(b"a") => PageLabelStyle::LowerAlpha,
        _ => PageLabelStyle::None,
    };

    let raw_prefix = text_of(dict, "P").unwrap_or_default();
    let prefix = clean_page_label(&raw_prefix, MAX_PAGE_LABEL_BYTES);

    let st = dict
        .get_dict("St")
        .ok()
        .flatten()
        .and_then(|v| v.as_int().ok())
        .map(|s| s.max(1) as u64)
        .unwrap_or(1);

    LabelRule { style, prefix, st }
}

fn format_page_label(rule: &LabelRule, offset: u64) -> String {
    let label = page_label(rule.style, &rule.prefix, rule.st.saturating_add(offset));
    clean_page_label(&label, MAX_PAGE_LABEL_BYTES)
}

fn text_of(object: &PdfObject, key: &str) -> Option<String> {
    let text = object.get_dict(key).ok()??;
    if !text.is_string().ok()? {
        return None;
    }
    text.as_string().ok()
}

fn name_of(object: &PdfObject, key: &str) -> Option<Vec<u8>> {
    let name = object.get_dict(key).ok()??;
    if !name.is_name().ok()? {
        return None;
    }
    name.as_name().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn make_pdf(page_count: usize, page_labels_obj: &str) -> Vec<u8> {
        let mut objects = Vec::new();
        // Object 1: Catalog
        objects.push(format!(
            "<< /Type /Catalog /Pages 2 0 R /PageLabels {page_labels_obj} >>"
        ));
        // Object 2: Pages
        let kids: Vec<String> = (0..page_count).map(|i| format!("{} 0 R", i + 3)).collect();
        objects.push(format!(
            "<< /Type /Pages /Kids [{}] /Count {} >>",
            kids.join(" "),
            page_count
        ));
        // Pages 3..3+page_count-1
        for _ in 0..page_count {
            objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        }

        // Build PDF
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn open_and_read_labels(pdf_bytes: &[u8]) -> Option<Vec<String>> {
        let doc = crate::engine::PdfDocument::from_bytes(pdf_bytes).expect("open document");
        doc.page_labels().expect("read page labels")
    }

    #[test]
    fn roman_numerals_lower_and_upper() {
        let pdf = make_pdf(5, "<< /Nums [ 0 << /S /r >> 3 << /S /R /St 10 >> ] >>");
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["i", "ii", "iii", "X", "XI"]);
    }

    #[test]
    fn alphabetic_style_lower_and_upper() {
        let pdf = make_pdf(
            4,
            "<< /Nums [ 0 << /S /a /St 25 >> 2 << /S /A /St 51 >> ] >>",
        );
        let labels = open_and_read_labels(&pdf).expect("has labels");
        // /a from 25: 25 -> y, 26 -> z
        // /A from 51: 51 -> YY, 52 -> ZZ
        assert_eq!(labels, vec!["y", "z", "YY", "ZZ"]);
    }

    #[test]
    fn prefix_and_start_number() {
        let pdf = make_pdf(3, "<< /Nums [ 0 << /P (Sec-) /S /D /St 10 >> ] >>");
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["Sec-10", "Sec-11", "Sec-12"]);
    }

    #[test]
    fn only_prefix_no_style() {
        let pdf = make_pdf(2, "<< /Nums [ 0 << /P (Cover) >> 1 << /P (Back) >> ] >>");
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["Cover", "Back"]);
    }

    #[test]
    fn starting_from_middle() {
        // Page 0 has no explicit rule -> default 1-based decimal ("1").
        // Page 1 onwards has prefix "App-"
        let pdf = make_pdf(3, "<< /Nums [ 1 << /P (App-) /S /D /St 1 >> ] >>");
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["1", "App-1", "App-2"]);
    }

    #[test]
    fn no_page_labels_returns_none() {
        let pdf = make_pdf(3, "null");
        let labels = open_and_read_labels(&pdf);
        assert_eq!(labels, None);
    }

    #[test]
    fn labels_equal_physical_page_numbers_returns_none() {
        // Explicit decimal 1, 2, 3 -> equals physical pages -> returns None
        let pdf = make_pdf(3, "<< /Nums [ 0 << /S /D /St 1 >> ] >>");
        let labels = open_and_read_labels(&pdf);
        assert_eq!(labels, None);
    }

    #[test]
    fn kids_tree_nested_valid() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string(),
            // 4: Root node with Kids
            "<< /Kids [5 0 R 6 0 R] >>".to_string(),
            // 5: Leaf node for page 0
            "<< /Nums [ 0 << /S /r >> ] >>".to_string(),
            // 6: Leaf node for page 1
            "<< /Nums [ 1 << /S /D /St 100 >> ] >>".to_string(),
        ];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let labels = open_and_read_labels(&out).expect("has labels");
        assert_eq!(labels, vec!["i", "100"]);
    }

    #[test]
    fn kids_cycle_to_self_finishes_under_one_second() {
        // Object 4 has /Kids [4 0 R] (cycle to self)
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Kids [4 0 R] /Nums [ 0 << /S /r >> ] >>".to_string(),
        ];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let start = Instant::now();
        let labels = open_and_read_labels(&out);
        let elapsed = start.elapsed();
        println!("kids_cycle_to_self elapsed: {:?}", elapsed);
        assert!(elapsed < Duration::from_secs(1));
        // Cycle detected: indirect object revisited, does not hang
        assert_eq!(labels, Some(vec!["i".to_string()]));
    }

    #[test]
    fn kids_cycle_to_ancestor_finishes_under_one_second() {
        // Object 4 has /Kids [5 0 R], and Object 5 has /Kids [4 0 R]
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Kids [5 0 R] >>".to_string(),
            "<< /Kids [4 0 R] /Nums [ 0 << /S /r >> ] >>".to_string(),
        ];

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let start = Instant::now();
        let labels = open_and_read_labels(&out);
        let elapsed = start.elapsed();
        println!("kids_cycle_to_ancestor elapsed: {:?}", elapsed);
        assert!(elapsed < Duration::from_secs(1));
        assert_eq!(labels, Some(vec!["i".to_string()]));
    }

    #[test]
    fn kids_shared_nodes_dag_finishes_under_one_second() {
        // Under limit: Object 4 has 20 /Kids pointing to the same child object 5
        let shared_kids_small = vec!["5 0 R"; 20].join(" ");
        let mut objects = Vec::new();
        objects.push("<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string());
        objects.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string());
        objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        objects.push(format!("<< /Kids [{shared_kids_small}] >>"));
        objects.push("<< /Nums [ 0 << /S /r >> ] >>".to_string());

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let start_small = Instant::now();
        let labels_small = open_and_read_labels(&out);
        let elapsed_small = start_small.elapsed();
        assert!(elapsed_small < Duration::from_secs(1));
        assert_eq!(labels_small, Some(vec!["i".to_string()]));

        // Exceeding total work limit: Object 4 has 500 /Kids pointing to child object 5 (> MAX_PAGE_LABEL_NODES)
        let shared_kids_large = vec!["5 0 R"; 500].join(" ");
        let mut objects_large = Vec::new();
        objects_large.push("<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string());
        objects_large.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string());
        objects_large.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        objects_large.push(format!("<< /Kids [{shared_kids_large}] >>"));
        objects_large.push("<< /Nums [ 0 << /S /r >> ] >>".to_string());

        let mut out_large = b"%PDF-1.7\n".to_vec();
        let mut offsets_large = Vec::new();
        for (i, body) in objects_large.iter().enumerate() {
            offsets_large.push(out_large.len());
            out_large.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref_large = out_large.len();
        out_large.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects_large.len() + 1).as_bytes(),
        );
        for offset in offsets_large {
            out_large.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out_large.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_large}\n%%EOF\n",
                objects_large.len() + 1
            )
            .as_bytes(),
        );

        let start_large = Instant::now();
        let labels_large = open_and_read_labels(&out_large);
        let elapsed_large = start_large.elapsed();
        println!("kids_shared_nodes_dag elapsed: {:?}", elapsed_large);
        assert!(elapsed_large < Duration::from_secs(1));
        // Exceeded MAX_PAGE_LABEL_NODES: safely falls back to None
        assert_eq!(labels_large, None);
    }

    #[test]
    fn huge_start_number_finishes_under_one_second() {
        // /St is 2147483647 (max i32) with Roman and Alpha styles
        let pdf = make_pdf(
            2,
            "<< /Nums [ 0 << /S /R /St 2147483647 >> 1 << /S /A /St 2147483647 >> ] >>",
        );
        let start = Instant::now();
        let labels = open_and_read_labels(&pdf).expect("has labels");
        let elapsed = start.elapsed();
        println!("huge_start_number elapsed: {:?}", elapsed);
        assert!(elapsed < Duration::from_secs(1));
        // Roman > 3999 falls back to decimal:
        assert_eq!(labels[0], "2147483647");
        // Alpha caps repeat at MAX_PAGE_LABEL_BYTES (64):
        assert_eq!(labels[1].len(), 64);
        assert!(labels[1].chars().all(|c| c == 'W'));
    }

    #[test]
    fn prefix_long_and_control_characters() {
        // Prefix contains control chars, bidi overrides (U+202E), and exceeds 64 bytes
        let long_raw = "Very-Long-Prefix-Exceeding-Sixty-Four-Bytes-Limit-1234567890-ABCDEFGHIJKLM\u{0000}\u{0007}\u{202E}";
        let pdf = make_pdf(
            1,
            &format!("<< /Nums [ 0 << /P ({long_raw}) /S /D /St 1 >> ] >>"),
        );
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels.len(), 1);
        let label = &labels[0];
        assert!(label.len() <= MAX_PAGE_LABEL_BYTES);
        assert!(!label.contains('\u{0000}'));
        assert!(!label.contains('\u{0007}'));
        assert!(!label.contains('\u{202E}'));
    }

    #[test]
    fn nums_keys_non_integer_or_out_of_order() {
        // Keys: 0 (valid), /Bad (non-int), -5 (negative), 100 (exceeds page count 2),
        // 0 (again: the last one counts, as in MuPDF), 1 (valid), 0 (out of order)
        let pdf = make_pdf(
            2,
            "<< /Nums [ 0 << /S /r >> /Bad << /S /D >> -5 << /S /D >> 100 << /S /D >> 0 << /S /A >> 1 << /P (Z-) /S /D >> 0 << /S /D >> ] >>",
        );
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["A", "Z-1"]);
    }

    #[test]
    fn sixteen_nodes_sharing_huge_kids_array_returns_none_under_one_second() {
        // 16 nodes sharing a /Kids array whose length exceeds MAX_PAGE_LABEL_ITEMS
        // Object 4: Root << /Kids 5 0 R >>
        // Object 5: Array [ 6 0 R ... 21 0 R, 0 0 ... 0 ] with length MAX_PAGE_LABEL_ITEMS + 2
        // Objects 6..=21: each << /Kids 5 0 R >>
        let target_len = MAX_PAGE_LABEL_ITEMS + 2;
        let mut kids_elements = Vec::with_capacity(target_len);
        for id in 6..=21 {
            kids_elements.push(format!("{id} 0 R"));
        }
        for _ in 0..(target_len - 16) {
            kids_elements.push("0".to_string());
        }

        let mut objects = Vec::new();
        objects.push("<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string());
        objects.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string());
        objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        objects.push("<< /Kids 5 0 R >>".to_string()); // obj 4
        objects.push(format!("[{}]", kids_elements.join(" "))); // obj 5
        for _ in 6..=21 {
            objects.push("<< /Kids 5 0 R >>".to_string()); // obj 6..=21
        }

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let doc = crate::engine::PdfDocument::from_bytes(&out).expect("open document");
        let start = Instant::now();
        let labels = doc.page_labels().expect("read page labels");
        let elapsed = start.elapsed();
        println!("sixteen_nodes_sharing_huge_kids elapsed: {:?}", elapsed);
        assert_eq!(labels, None);
        assert!(elapsed < Duration::from_secs(1));
    }

    #[test]
    fn sixteen_nodes_sharing_huge_nums_array_returns_none_under_one_second() {
        // 16 nodes sharing a /Nums array whose length exceeds MAX_PAGE_LABEL_ITEMS
        // Object 4: Root << /Kids [ 6 0 R ... 21 0 R ] >>
        // Object 5: Array [ 0 0 ... 0 ] with length MAX_PAGE_LABEL_ITEMS + 2
        // Objects 6..=21: each << /Nums 5 0 R >>
        let target_len = MAX_PAGE_LABEL_ITEMS + 2;
        let nums_elements = "0 ".repeat(target_len);

        let mut objects = Vec::new();
        objects.push("<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_string());
        objects.push("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string());
        objects.push("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string());
        let kids_refs: Vec<String> = (6..=21).map(|id| format!("{id} 0 R")).collect();
        objects.push(format!("<< /Kids [{}] >>", kids_refs.join(" "))); // obj 4
        objects.push(format!("[{nums_elements}]")); // obj 5
        for _ in 6..=21 {
            objects.push("<< /Nums 5 0 R >>".to_string()); // obj 6..=21
        }

        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );

        let doc = crate::engine::PdfDocument::from_bytes(&out).expect("open document");
        let start = Instant::now();
        let labels = doc.page_labels().expect("read page labels");
        let elapsed = start.elapsed();
        println!("sixteen_nodes_sharing_huge_nums elapsed: {:?}", elapsed);
        assert_eq!(labels, None);
        assert!(elapsed < Duration::from_secs(1));
    }

    /// The labels after `edits` (first page, page count, style, prefix, start), read back from
    /// the file that is saved.
    fn relabelled(
        pdf: &[u8],
        edits: &[(u32, u32, PageLabelStyle, &str, u32)],
    ) -> Option<Vec<String>> {
        let mut doc = crate::engine::PdfDocument::from_bytes(pdf).expect("open document");
        for &(first, count, style, prefix, start) in edits {
            doc.set_page_labels(first, count, style, prefix, start)
                .expect("set labels");
        }
        let now = doc.page_labels().expect("read page labels");
        let mut saved = Vec::new();
        doc.doc.write_to(&mut saved).expect("save");
        assert_eq!(open_and_read_labels(&saved), now, "after saving");
        now
    }

    #[test]
    fn a_document_without_labels_gets_them_for_the_pages_chosen() {
        use PageLabelStyle::{Decimal, LowerRoman, None as NoNumber};
        let pdf = make_pdf(6, "null");
        // The pages after the front matter keep their own numbers until they get others.
        assert_eq!(
            relabelled(&pdf, &[(0, 3, LowerRoman, "", 1)]).unwrap(),
            ["i", "ii", "iii", "4", "5", "6"]
        );
        assert_eq!(
            relabelled(&pdf, &[(0, 3, LowerRoman, "", 1), (3, 3, Decimal, "", 1)]).unwrap(),
            ["i", "ii", "iii", "1", "2", "3"]
        );
        assert_eq!(
            relabelled(&pdf, &[(2, 2, Decimal, "附錄-", 7)]).unwrap(),
            ["1", "2", "附錄-7", "附錄-8", "5", "6"]
        );
        assert_eq!(
            relabelled(&pdf, &[(5, 1, NoNumber, "Back", 1)]).unwrap(),
            ["1", "2", "3", "4", "5", "Back"]
        );
    }

    #[test]
    fn the_labels_of_the_other_pages_stay_as_they_were() {
        use PageLabelStyle::{Decimal, UpperAlpha};
        // A prefix in UTF-16, a tree of two levels, and nothing said about the first page.
        let pdf = make_pdf(
            9,
            "<< /Kids [ << /Limits [1 1] /Nums [ 1 << /S /r /St 3 >> ] >> \
             << /Limits [5 5] /Nums [ 5 << /S /A /P <FEFF9644002D> >> ] >> ] >>",
        );
        let before = open_and_read_labels(&pdf).unwrap();
        assert_eq!(
            before,
            ["1", "iii", "iv", "v", "vi", "附-A", "附-B", "附-C", "附-D"]
        );
        for first in 0..9u32 {
            for count in 1..=(9 - first) {
                let after = relabelled(&pdf, &[(first, count, Decimal, "n", 20)]).unwrap();
                for (page, label) in after.iter().enumerate() {
                    let page = page as u32;
                    let expected = if (first..first + count).contains(&page) {
                        format!("n{}", 20 + page - first)
                    } else {
                        before[page as usize].clone()
                    };
                    assert_eq!(label, &expected, "page {page} of {first}+{count}");
                }
            }
        }
        // Labels over labels.
        assert_eq!(
            relabelled(&pdf, &[(1, 6, Decimal, "", 1), (2, 2, UpperAlpha, "", 1)]).unwrap(),
            ["1", "1", "A", "B", "4", "5", "6", "附-C", "附-D"]
        );
    }

    #[test]
    fn labels_that_say_nothing_new_and_removed_ones_leave_the_document() {
        let pdf = make_pdf(4, "<< /Nums [ 0 << /S /r >> ] >>");
        let mut doc = crate::engine::PdfDocument::from_bytes(&pdf).unwrap();
        assert!(has_labels(&doc));
        doc.set_page_labels(0, 4, PageLabelStyle::Decimal, "", 1)
            .unwrap();
        assert!(!has_labels(&doc));

        let mut doc = crate::engine::PdfDocument::from_bytes(&pdf).unwrap();
        doc.remove_page_labels().unwrap();
        assert!(!has_labels(&doc));
        doc.remove_page_labels().unwrap(); // None to remove.
        assert_eq!(doc.page_labels().unwrap(), None);
    }

    #[test]
    fn a_damaged_tree_is_refused_and_can_be_removed() {
        for tree in ["7", "<< /Kids [ 1 0 R 1 0 R ] >>"] {
            let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, tree)).unwrap();
            assert!(
                matches!(
                    doc.set_page_labels(0, 1, PageLabelStyle::Decimal, "", 5),
                    Err(EngineError::CorruptedPageLabels)
                ),
                "{tree}"
            );
            doc.remove_page_labels().unwrap();
            doc.set_page_labels(0, 1, PageLabelStyle::Decimal, "", 5)
                .unwrap();
            assert_eq!(doc.page_labels().unwrap().unwrap(), ["5", "2", "3"]);
        }
        // What this module passes over when it reads, other readers may not: nothing is rewritten.
        for tree in [
            "<< /Nums [ 2 << /S /r >> 0 << /S /D /P (A-) >> ] >>", // Out of order.
            "<< /Nums [ 0 << /S /r >> 1.0 << /S /D >> ] >>",
            "<< /Nums [ 0 << /S /r >> 1 (A) ] >>",
            "<< /Nums [ 0 << /S /r >> 1 ] >>",
            "<< /Kids [ << /Nums [ 0 << /S /r >> ] >> 5 ] >>",
            "<< /Kids [ << /Nums [ 0 << /S /r >> ] >> << /Nums 5 >> ] >>",
            "<< /Nums [ 0 << /S /r >> 7 << /S /D >> 1 << /S /A >> ] >>", // Out of order, past the end.
            "<< /Nums [ 0 << /S /r >> ] /Kids [ << /Nums [ 1 << /S /A >> ] >> ] >>",
        ] {
            let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, tree)).unwrap();
            let before = doc.page_labels().unwrap();
            assert!(
                matches!(
                    doc.set_page_labels(2, 1, PageLabelStyle::Decimal, "", 5),
                    Err(EngineError::CorruptedPageLabels)
                ),
                "{tree}"
            );
            assert_eq!(doc.page_labels().unwrap(), before, "{tree}");
            doc.remove_page_labels().unwrap();
            assert_eq!(doc.page_labels().unwrap(), None);
        }
        // More levels than are read: the labels further down would be lost.
        let mut deep = "<< /Nums [ 0 << /S /r >> ] >>".to_owned();
        for _ in 0..20 {
            deep = format!("<< /Kids [ {deep} ] >>");
        }
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, &deep)).unwrap();
        assert!(matches!(
            doc.set_page_labels(0, 1, PageLabelStyle::Decimal, "", 5),
            Err(EngineError::CorruptedPageLabels)
        ));
    }

    fn has_labels(doc: &crate::engine::PdfDocument) -> bool {
        let root = doc.doc.catalog().unwrap().get_dict("PageLabels").unwrap();
        root.is_some_and(|root| !root.is_null().unwrap())
    }

    /// Whether there are labels of no page, or two for one, which readers could take either way.
    fn has_unused(doc: &crate::engine::PdfDocument) -> bool {
        let count = doc.page_count().unwrap() as usize;
        let root = doc.doc.catalog().unwrap().get_dict("PageLabels").unwrap();
        root.is_some_and(|root| read_entries(&root, count).unwrap().unwrap().unused)
    }

    /// The labels the document has now, which MuPDF reads in the same way, and in the saved file.
    fn labels_everywhere(doc: &crate::engine::PdfDocument) -> Vec<String> {
        let count = doc.page_count().unwrap() as usize;
        let now = doc.page_labels().unwrap();
        let now = now.unwrap_or_else(|| (1..=count).map(|page| page.to_string()).collect());
        let mupdf: Vec<String> = (0..count)
            .map(|page| doc.doc.page_label(page).unwrap())
            .collect();
        assert_eq!(now, mupdf);
        assert!(!has_unused(doc));
        let mut saved = Vec::new();
        doc.doc.write_to(&mut saved).expect("save");
        assert_eq!(open_and_read_labels(&saved), doc.page_labels().unwrap());
        now
    }

    #[test]
    fn pages_deleted_or_moved_take_their_section_with_them() {
        use PageLabelStyle::{Decimal, LowerRoman, None as NoNumber};
        // A cover without a number, and the rest from 1.
        let labelled = || {
            let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(5, "null")).unwrap();
            doc.set_page_labels(0, 1, NoNumber, "Cover", 1).unwrap();
            doc.set_page_labels(1, 4, Decimal, "", 1).unwrap();
            assert_eq!(labels_everywhere(&doc), ["Cover", "1", "2", "3", "4"]);
            doc
        };
        let mut doc = labelled();
        doc.delete_pages(&[0]).unwrap();
        assert_eq!(doc.page_labels().unwrap(), None); // 1 to 4, as the pages are numbered.
        labels_everywhere(&doc);
        // Labelling another page afterwards does not bring the cover back.
        doc.set_page_labels(3, 1, NoNumber, "Back", 1).unwrap();
        assert_eq!(labels_everywhere(&doc), ["1", "2", "3", "Back"]);

        let mut doc = labelled();
        doc.move_pages(&[0], 5).unwrap();
        assert_eq!(labels_everywhere(&doc), ["1", "2", "3", "4", "5"]);

        // Three sections, the middle one of one page.
        let mut doc = labelled();
        doc.set_page_labels(0, 5, LowerRoman, "", 1).unwrap();
        doc.set_page_labels(2, 1, NoNumber, "Plate", 1).unwrap();
        assert_eq!(labels_everywhere(&doc), ["i", "ii", "Plate", "iv", "v"]);
        doc.delete_pages(&[2]).unwrap();
        assert_eq!(labels_everywhere(&doc), ["i", "ii", "iv", "v"]);
        doc.insert_blank_page(0, 0).unwrap();
        assert_eq!(labels_everywhere(&doc).len(), 5);
    }

    /// The page each label dictionary of the document starts at.
    fn starts(doc: &crate::engine::PdfDocument) -> Vec<i32> {
        let Some(root) = doc.doc.catalog().unwrap().get_dict("PageLabels").unwrap() else {
            return Vec::new();
        };
        let nums = root.get_dict("Nums").unwrap().unwrap();
        (0..nums.len().unwrap() as i32)
            .step_by(2)
            .map(|at| nums.get_array(at).unwrap().unwrap().as_int().unwrap())
            .collect()
    }

    #[test]
    fn a_section_at_the_end_goes_with_its_pages() {
        // The prefix of pages that are gone must not stay in the file.
        let back = "<< /Nums [ 0 << /S /r >> 4 << /P (Confidential) >> ] >>";
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(5, back)).unwrap();
        doc.delete_pages(&[4]).unwrap();
        assert_eq!(starts(&doc), [0]);
        assert_eq!(labels_everywhere(&doc), ["i", "ii", "iii", "iv"]);
        // The only section there is: the document has no labels any more.
        let only = "<< /Nums [ 4 << /P (Confidential) >> ] >>";
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(5, only)).unwrap();
        doc.delete_pages(&[4]).unwrap();
        assert!(!has_labels(&doc));
    }

    /// Every choice of pages deleted, moved to every place, and a page put in everywhere.
    #[test]
    fn pages_that_stay_keep_their_labels_and_the_others_take_those_of_where_they_land() {
        const PAGES: u32 = 6;
        // Each page from `first` on has a section of its own; those before have plain numbers.
        for first in [0, 1, 3, PAGES - 1] {
            let sections: String = (first..PAGES)
                .map(|page| format!("{page} << /P (page {page}) >> "))
                .collect();
            let bytes = make_pdf(PAGES as usize, &format!("<< /Nums [ {sections}] >>"));
            let open = || crate::engine::PdfDocument::from_bytes(&bytes).unwrap();
            // The labels of pages in `order`: the number of one that stayed, or None.
            let labels = |order: &[Option<u32>]| {
                let mut labels: Vec<String> = Vec::new();
                for (page, number) in order.iter().zip(1..) {
                    labels.push(match (page, labels.last()) {
                        (Some(page), _) if *page >= first => format!("page {page}"),
                        (_, Some(label)) if label.starts_with("page") => label.clone(),
                        _ => format!("{number}"),
                    });
                }
                labels
            };
            for at in 0..=PAGES {
                let mut order: Vec<_> = (0..PAGES).map(Some).collect();
                order.insert(at as usize, None);
                let mut doc = open();
                doc.insert_blank_page(at, 0).unwrap();
                assert_eq!(
                    labels_everywhere(&doc),
                    labels(&order),
                    "{first}: put at {at}"
                );
            }
            for choice in 1..1u32 << PAGES {
                let (chosen, others): (Vec<u32>, Vec<u32>) =
                    (0..PAGES).partition(|page| choice & 1 << page != 0);
                if !others.is_empty() {
                    let order: Vec<_> = others.iter().copied().map(Some).collect();
                    let mut doc = open();
                    doc.delete_pages(&chosen).unwrap();
                    assert_eq!(
                        labels_everywhere(&doc),
                        labels(&order),
                        "{first}: {chosen:?} out"
                    );
                }
                for before in 0..=PAGES {
                    let others_before = |page| others.iter().filter(|&&other| other < page).count();
                    let start = others_before(before);
                    let mut order: Vec<_> = others.iter().copied().map(Some).collect();
                    // One with the same pages before it as it had stays where it was.
                    let moved = chosen
                        .iter()
                        .map(|&page| (others_before(page) == start).then_some(page));
                    order.splice(start..start, moved);
                    let mut doc = open();
                    doc.move_pages(&chosen, before).unwrap();
                    assert_eq!(
                        labels_everywhere(&doc),
                        labels(&order),
                        "{first}: {chosen:?} before {before}"
                    );
                }
            }
        }
    }

    #[test]
    fn labels_of_no_page_at_all_are_as_good_as_none() {
        for tree in [
            "<< /Nums [ 5 << /P (Confidential) >> ] >>",
            "<< /Nums [] >>",
        ] {
            let opened = || crate::engine::PdfDocument::from_bytes(&make_pdf(3, tree)).unwrap();
            let mut doc = opened();
            doc.insert_blank_page(0, 0).unwrap();
            assert!(!has_labels(&doc));
            let mut doc = opened();
            doc.move_pages(&[2], 0).unwrap();
            assert!(!has_labels(&doc));
            let mut doc = opened();
            doc.insert_pages(0, &make_pdf(2, "null"), &[]).unwrap();
            assert!(!has_labels(&doc));
        }
    }

    #[test]
    fn an_empty_list_next_to_the_labels_is_no_damage() {
        let tree = "<< /Kids [] /Nums [ 0 << /S /r >> ] >>";
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, tree)).unwrap();
        doc.set_page_labels(2, 1, PageLabelStyle::None, "Back", 1)
            .unwrap();
        assert_eq!(labels_everywhere(&doc), ["i", "ii", "Back"]);
    }

    #[test]
    fn a_section_without_pages_in_the_file_does_not_come_back() {
        // As this app saved it before: the cover was deleted, its label was not.
        let gone = "<< /Nums [ 0 << /P (Cover) >> 0 << /S /r >> ] >>";
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, gone)).unwrap();
        assert_eq!(doc.page_labels().unwrap().unwrap(), ["i", "ii", "iii"]);
        doc.insert_blank_page(0, 0).unwrap();
        assert!(!labels_everywhere(&doc).contains(&"Cover".to_owned()));
        assert_eq!(starts(&doc).iter().filter(|&&page| page == 0).count(), 1);
    }

    /// Labels and pages changed in any order: what is shown stays what MuPDF reads in the file.
    #[test]
    fn after_any_edits_the_labels_are_those_mupdf_reads() {
        const STYLES: [PageLabelStyle; 4] = [
            PageLabelStyle::Decimal,
            PageLabelStyle::LowerRoman,
            PageLabelStyle::UpperAlpha,
            PageLabelStyle::None,
        ];
        let mut seed = 1007u32;
        // A number below `end`, the same ones on every run.
        let mut below = |end: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % end
        };
        for _ in 0..40 {
            let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(6, "null")).unwrap();
            let mut steps = Vec::new();
            for _ in 0..8 {
                let count = doc.page_count().unwrap();
                let (page, style) = (below(count), STYLES[below(4) as usize]);
                let step = match below(5) {
                    0 if count > 1 => {
                        doc.delete_pages(&[page]).unwrap();
                        format!("delete {page}")
                    }
                    1 => {
                        let before = below(count + 1);
                        let mut pages = vec![page, below(count)];
                        pages.dedup();
                        doc.move_pages(&pages, before).unwrap();
                        format!("move {pages:?} before {before}")
                    }
                    2 => {
                        doc.insert_blank_page(page, 0).unwrap();
                        format!("insert at {page}")
                    }
                    _ => {
                        let pages = 1 + below(count - page);
                        let start = 1 + below(5);
                        doc.set_page_labels(page, pages, style, "p", start).unwrap();
                        format!("label {page}+{pages} {style:?} from {start}")
                    }
                };
                steps.push(step);
                assert!(!has_unused(&doc), "{steps:?}");
                let count = doc.page_count().unwrap();
                let shown = doc.page_labels().unwrap();
                for page in 0..count as usize {
                    let shown = match &shown {
                        Some(labels) => labels[page].clone(),
                        None => (page + 1).to_string(),
                    };
                    assert_eq!(
                        shown,
                        doc.doc.page_label(page).unwrap(),
                        "{page}: {steps:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn pages_the_document_does_not_have_are_refused() {
        let mut doc = crate::engine::PdfDocument::from_bytes(&make_pdf(3, "null")).unwrap();
        for (first, count) in [(0, 4), (3, 1), (0, 0), (u32::MAX, 2)] {
            assert!(
                matches!(
                    doc.set_page_labels(first, count, PageLabelStyle::Decimal, "", 1),
                    Err(EngineError::PageOutOfRange(_))
                ),
                "{first}+{count}"
            );
        }
        assert_eq!(doc.page_labels().unwrap(), None);
    }
}
