//! The tables of a page as plain grids (#964): the ones the Word export finds (`find_tables`), with
//! the place, the merge and the text of each cell and without how it looks, and rows and narrow
//! tables that stay paragraphs there (`Purpose::Tables`). The Excel export writes them
//! (`engine/xlsx.rs`).

use mupdf::Page;

use super::{
    LayoutLimitExceeded, Purpose, TableCell, TableDoc, extract_page_raw, find_tables, limit_lines,
};
use crate::engine::EngineError;
use crate::engine::docx::Pictures;

/// A table: its cells row by row, from left to right. No two cells cover the same place.
pub(in crate::engine) struct TableGrid {
    pub(in crate::engine) col_widths_pt: Vec<f32>,
    pub(in crate::engine) row_count: usize,
    pub(in crate::engine) cells: Vec<GridCell>,
}

/// A cell and the rows and columns it covers, the first ones 0.
pub(in crate::engine) struct GridCell {
    pub(in crate::engine) row: usize,
    pub(in crate::engine) col: usize,
    pub(in crate::engine) row_span: usize,
    pub(in crate::engine) col_span: usize,
    /// The paragraphs of the cell, a line each; empty for an empty cell.
    pub(in crate::engine) text: String,
    /// Whether the text is one piece of letters of one size on one line, close together and within the
    /// cell. In `123` with a small or raised `4` behind it, the last digit may be the number of a
    /// footnote, and what goes over the border may be two numbers.
    pub(in crate::engine) one_piece: bool,
}

/// The tables of `page`, `width_pt` by `height_pt`, from top to bottom. The page is refused if it
/// is beyond the limits of `layout.rs`: tables may be on it that were not looked for. (The Word
/// export writes such a page as paragraphs, which keep its words. Here they would be lost.)
pub(in crate::engine) fn page_tables(
    page: &Page,
    width_pt: f32,
    height_pt: f32,
) -> Result<Vec<TableGrid>, EngineError> {
    // The pictures take no part but for where they are, so none is kept from page to page.
    let raw = extract_page_raw(
        page,
        width_pt,
        height_pt,
        &Pictures::default(),
        Purpose::Tables,
    )?;
    let Some(mut raw) = raw else {
        return Err(EngineError::TablesTooComplex);
    };
    limit_lines(&mut raw);
    let mut tables = find_tables(&mut raw, Purpose::Tables)
        .map_err(|LayoutLimitExceeded| EngineError::TablesTooComplex)?;
    tables.sort_by(|a, b| {
        (a.bounds.y0.total_cmp(&b.bounds.y0)).then(a.bounds.x0.total_cmp(&b.bounds.x0))
    });
    Ok(tables.iter().map(grid_of).collect())
}

fn grid_of(table: &TableDoc) -> TableGrid {
    let mut cells = Vec::new();
    for (row, in_row) in table.rows.iter().enumerate() {
        let mut col = 0;
        for cell in in_row {
            // What goes on from the row above is part of the cell there, and has no text.
            if cell.v_merge != Some(false) {
                let below = &table.rows[row + 1..];
                let row_span = if cell.v_merge == Some(true) {
                    1 + (below.iter())
                        .take_while(|next| goes_on(next, col, cell.col_span))
                        .count()
                } else {
                    1
                };
                cells.push(GridCell {
                    row,
                    col,
                    row_span,
                    col_span: cell.col_span,
                    text: text_of(cell),
                    one_piece: cell.one_piece,
                });
            }
            col += cell.col_span;
        }
    }
    TableGrid {
        col_widths_pt: table.col_widths_pt.clone(),
        row_count: table.rows.len(),
        cells,
    }
}

/// Whether the cell above, `span` columns from `col` on, goes on in `row`.
fn goes_on(row: &[TableCell], col: usize, span: usize) -> bool {
    let mut at = 0;
    for cell in row {
        if at == col {
            return cell.col_span == span && cell.v_merge == Some(false);
        }
        at += cell.col_span;
    }
    false
}

fn text_of(cell: &TableCell) -> String {
    let mut lines: Vec<String> = Vec::new();
    for para in &cell.paras {
        let line: String = para.spans.iter().map(|span| span.text.as_str()).collect();
        let line = line.trim();
        if !line.is_empty() {
            lines.push(line.to_owned());
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::PdfDocument;

    #[test]
    fn pictures_are_where_they_are_for_word_and_not_decoded() {
        let folder =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/corpus/benign");
        for name in ["image-only.pdf", "docx-picture-beside-text.pdf"] {
            let pdf = std::fs::read(folder.join(name)).unwrap();
            let page = PdfDocument::from_bytes(&pdf).unwrap().load_page(0).unwrap();
            let read = |purpose| {
                extract_page_raw(&page, 612.0, 792.0, &Pictures::default(), purpose)
                    .unwrap()
                    .unwrap()
                    .imgs
            };
            let (word, tables) = (read(Purpose::Word), read(Purpose::Tables));
            assert!(!word.is_empty());
            assert_eq!(word.len(), tables.len());
            for (word, table) in word.iter().zip(&tables) {
                assert_eq!(
                    (word.x0, word.y0, word.x1, word.y1),
                    (table.x0, table.y0, table.x1, table.y1)
                );
                assert!(!word.png_bytes.is_empty() && table.png_bytes.is_empty());
            }
        }
    }
}
