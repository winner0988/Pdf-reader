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
    let Some(entries) = read_entries(root, page_count)? else {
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

/// The label dictionaries of the tree at `root` in the order of their pages, without those that
/// break the rules; `None` if the tree exceeds the bounds of this module.
fn read_entries(root: &PdfObject, page_count: usize) -> Result<Option<Vec<Entry>>, EngineError> {
    let mut visited_indirect = HashSet::new();
    let mut total_nodes = 0usize;
    let mut total_items = 0usize;
    let mut entries: Vec<Entry> = Vec::new();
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
            continue;
        }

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
                for i in 0..pair_count {
                    let key_idx = i32::try_from(2 * i).unwrap_or(i32::MAX);
                    let val_idx = i32::try_from(2 * i + 1).unwrap_or(i32::MAX);

                    let Some(key_obj) = nums.get_array(key_idx)? else {
                        continue;
                    };
                    let Some(val_obj) = nums.get_array(val_idx)? else {
                        continue;
                    };

                    // Key must be an integer, >= 0 and within document page count
                    let Ok(true) = key_obj.is_int() else {
                        continue;
                    };
                    let Ok(k) = key_obj.as_int() else {
                        continue;
                    };
                    if k < 0 || (k as usize) >= page_count {
                        continue;
                    }
                    let key = k as u32;

                    // Number tree keys must be strictly ascending
                    if let Some(&(last_k, ..)) = entries.last()
                        && key <= last_k
                    {
                        continue;
                    }

                    // Value must be a dictionary
                    let Ok(true) = val_obj.is_dict() else {
                        continue;
                    };

                    let rule = parse_label_dict(&val_obj);
                    entries.push((key, rule, val_obj));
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
    let mut catalog = doc.catalog()?;
    let root = match catalog.get_dict("PageLabels")? {
        Some(root) if !root.is_null()? => Some(root),
        _ => None,
    };
    let entries = match &root {
        // A tree this module does not read to its end: some labels would be lost.
        Some(root) => {
            read_entries(root, page_count as usize)?.ok_or(EngineError::CorruptedPageLabels)?
        }
        None => Vec::new(),
    };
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

    let mut nums = doc.new_array()?;
    for (page, dict) in labels {
        nums.array_push(PdfObject::new_int(
            i32::try_from(page).map_err(|_| EngineError::CorruptedPageLabels)?,
        )?)?;
        nums.array_push(dict)?;
    }
    let mut tree = doc.new_dict()?;
    tree.dict_put("Nums", nums)?;
    catalog.dict_put("PageLabels", tree)?;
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
        // 0 (out of order, <= previous 0), 1 (valid)
        let pdf = make_pdf(
            2,
            "<< /Nums [ 0 << /S /r >> /Bad << /S /D >> -5 << /S /D >> 100 << /S /D >> 0 << /S /D >> 1 << /P (Z-) /S /D >> ] >>",
        );
        let labels = open_and_read_labels(&pdf).expect("has labels");
        assert_eq!(labels, vec!["i", "Z-1"]);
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
        let has = |doc: &crate::engine::PdfDocument| doc.has_page_labels().unwrap();
        let pdf = make_pdf(4, "<< /Nums [ 0 << /S /r >> ] >>");
        let mut doc = crate::engine::PdfDocument::from_bytes(&pdf).unwrap();
        assert!(has(&doc));
        doc.set_page_labels(0, 4, PageLabelStyle::Decimal, "", 1)
            .unwrap();
        assert!(!has(&doc));

        let mut doc = crate::engine::PdfDocument::from_bytes(&pdf).unwrap();
        doc.remove_page_labels().unwrap();
        assert!(!has(&doc));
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
