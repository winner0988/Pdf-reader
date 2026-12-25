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
/// one `first` points shorter. As Arial Bold is wide, words are whole unless they are longer than a
/// line, no mark that closes begins a line and none that opens ends one. Written without a look at
/// how the exporter estimates it.
fn word_lines(text: &str, size: f64, room: f64, first: f64) -> usize {
    let width = |c: char| {
        size * match c {
            'W' => 0.944,
            'M' | 'm' | '%' => 0.889,
            '@' => 1.015,
            'A'..='Z' | 'w' => 0.778,
            ' ' => 0.278,
            '!'..='~' => 0.611,
            _ => 1.0,
        }
    };
    let closes = |c: char| "，。、；：？！」』）".contains(c);
    let opens = |c: char| "「『（".contains(c);
    // What stays together.
    let mut pieces: Vec<String> = Vec::new();
    for c in text.chars() {
        let glued = pieces.last().is_some_and(|piece| {
            let last = piece.chars().last().unwrap();
            closes(c) || opens(last) || (c.is_ascii_graphic() && last.is_ascii_graphic())
        });
        if glued {
            pieces.last_mut().unwrap().push(c);
        } else {
            pieces.push(c.to_string());
        }
    }
    let (mut count, mut at) = (1, first);
    for piece in pieces {
        let long: f64 = piece.chars().map(width).sum();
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

/// Checks that Word shows every letter of the vertical text in cells: it hides the lines a cell has
/// no room for. The number of such cells.
fn assert_all_in_sight(xml: &str) -> usize {
    let mut cells = 0;
    for row in vertical_rows(xml) {
        let height = number(row, "w:trHeight w:val") / 20.0;
        assert!(height > 0.0, "a row with vertical text has a height: {row}");
        for cell in vertical_cells(row) {
            cells += 1;
            // The cells of a table with borders have margins.
            let margins = if xml.contains("<w:insideV") || cell.contains("<w:left w:val") {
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
                        .map(|rest| rest.split('"').next().unwrap().parse::<f64>().unwrap() / 2.0)
                        .fold(0.0, f64::max);
                    let left = number(paragraph, "w:left") / 20.0;
                    let first = number(paragraph, "w:firstLine") / 20.0;
                    let lines = word_lines(&xml_unescape(&text), size, height - left, first);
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
    let edge = left + number(table, "w:tblInd w:w") / 20.0 + number(table, "w:tblW w:w") / 20.0;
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
    assert!((42.0 * 14.0..43.0 * 14.0).contains(&length), "{length}");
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
                match random(0, 12) {
                    _ if long_words => {
                        let letter = ['W', 'M', 'e'][random(0, 3) as usize];
                        text.extend((0..random(5, 16)).map(|_| letter));
                        text.push(' ');
                    }
                    0 => text.push_str(words[random(0, words.len() as u32) as usize]),
                    1 => text.push('，'),
                    2 => text.push_str("「宇宙」"),
                    3 => text.push_str("——"),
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
