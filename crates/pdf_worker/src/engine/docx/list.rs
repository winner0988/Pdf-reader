//! Lists for the Word export that keeps the layout (ADR 0041, #879, card C): which lines are items
//! of a bulleted or numbered list, and the `word/numbering.xml` that shows their bullets and
//! numbers (`w:numPr`).
//!
//! The rule that decides everything here: Word must show what the page showed. The bullet or number
//! is taken out of the text and counted by Word instead, so a wrong list would not only look odd,
//! it would change what the document says. Therefore
//! - a run of numbers is a list only if at least two items follow one another, each one more than
//!   the one before, in the same format and at the same place, and it is a definition of its own
//!   that starts at the first number: nothing else in the document can make it count differently;
//! - a number is accepted only if Word writes that value the way the page does ("01." is no 1);
//! - a dash, a star or a dot is a bullet only if at least two lines start with it;
//! - whatever is unsure stays the text it is.

use std::cell::OnceCell;
use std::fmt::Write as _;
use std::rc::Rc;

use super::layout::TextSeg;
use super::{Family, Style, XML_HEADER, escape, is_wide, write_run_rpr};

/// The most levels a list may have: Word has nine (`w:ilvl` 0 to 8). A deeper one stays text.
pub(super) const MAX_LIST_LEVELS: usize = 9;
/// The most list definitions (`w:num`) in a document: the lists after them stay text. Word keeps
/// fewer than 2,048 of them; a document of a thousand pages has one list a page.
pub(super) const MAX_LISTS: usize = 1_000;
/// How far from its text a bullet or number may stand, in points: half an inch, the distance of
/// Word's own tab stops. Further away it is a column of its own.
const MAX_MARKER_GAP_PT: f32 = 36.0;
/// The highest number an item may have: a longer one is a year or an amount.
const MAX_ITEM_NUMBER: u32 = 999;

/// Characters that are a bullet wherever they open a line. The empty circle and square are not
/// here: on forms they are boxes to tick, which must stay something a reader can change.
fn is_bullet(c: char) -> bool {
    matches!(
        c,
        '•' | '◦'
            | '‣'
            | '⁃'
            | '▪'
            | '▫'
            | '●'
            | '■'
            | '◆'
            | '◇'
            | '❖'
            | '➢'
            | '➤'
            | '✓'
            | '✔'
            // The bullets of Symbol and Wingdings, which have no letters of their own.
            | '\u{F0B7}'
            | '\u{F0A7}'
            | '\u{F0D8}'
            | '\u{F0FC}'
            | '\u{F076}'
    )
}

/// Whether the bullet is one of Wingdings, as in Word's own lists: the same letter of Symbol, the
/// font that private-use letters are written in, is a club or a brace.
fn is_wingding(c: char) -> bool {
    matches!(c, '\u{F0A7}' | '\u{F0D8}' | '\u{F0FC}' | '\u{F076}')
}

/// Characters that open an item only if another line does the same: they are also dashes, minus
/// signs, notes and separators.
fn is_weak_bullet(c: char) -> bool {
    matches!(c, '-' | '–' | '−' | '*' | '·' | '・')
}

/// The ways an item is numbered that Word can show the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum NumberFormat {
    Decimal,
    LowerLetter,
    UpperLetter,
    LowerRoman,
    UpperRoman,
    /// 一, 二, … 十, 十一, … 九十九.
    Chinese,
}

const CHINESE_DIGITS: [char; 9] = ['一', '二', '三', '四', '五', '六', '七', '八', '九'];

impl NumberFormat {
    const ALL: [Self; 6] = [
        Self::Decimal,
        Self::LowerLetter,
        Self::UpperLetter,
        Self::LowerRoman,
        Self::UpperRoman,
        Self::Chinese,
    ];

    fn as_ooxml(self) -> &'static str {
        match self {
            Self::Decimal => "decimal",
            Self::LowerLetter => "lowerLetter",
            Self::UpperLetter => "upperLetter",
            Self::LowerRoman => "lowerRoman",
            Self::UpperRoman => "upperRoman",
            Self::Chinese => "taiwaneseCountingThousand",
        }
    }

    /// `number` as Word shows it, within the range where every reader shows it the same.
    fn show(self, number: u32) -> Option<String> {
        let letter = |first: u8| {
            (1..=26)
                .contains(&number)
                .then(|| char::from(first + (number - 1) as u8).to_string())
        };
        match self {
            Self::Decimal => (1..=MAX_ITEM_NUMBER)
                .contains(&number)
                .then(|| number.to_string()),
            Self::LowerLetter => letter(b'a'),
            Self::UpperLetter => letter(b'A'),
            Self::LowerRoman => (1..=39).contains(&number).then(|| {
                let ones = ["", "i", "ii", "iii", "iv", "v", "vi", "vii", "viii", "ix"];
                "x".repeat(number as usize / 10) + ones[number as usize % 10]
            }),
            Self::UpperRoman => Self::LowerRoman
                .show(number)
                .map(|text| text.to_ascii_uppercase()),
            Self::Chinese => (1..=99).contains(&number).then(|| {
                let (tens, ones) = (number as usize / 10, number as usize % 10);
                let mut text = String::new();
                if tens > 1 {
                    text.push(CHINESE_DIGITS[tens - 1]);
                }
                if tens > 0 {
                    text.push('十');
                }
                if ones > 0 {
                    text.push(CHINESE_DIGITS[ones - 1]);
                }
                text
            }),
        }
    }

    /// The number `text` is, if Word shows that number as `text`.
    fn read(self, text: &str) -> Option<u32> {
        if self == Self::Decimal {
            let number = text.parse().ok()?;
            return (self.show(number).as_deref() == Some(text)).then_some(number);
        }
        (1..=99).find(|&number| self.show(number).as_deref() == Some(text))
    }
}

/// What a line opens with that may be the bullet or the number of an item.
#[derive(Clone, PartialEq, Debug)]
struct Marker {
    kind: MarkerKind,
    /// The bytes it takes of the line's text, with the spaces behind it.
    len: usize,
    /// Whether there is a space behind it.
    spaced: bool,
}

#[derive(Clone, PartialEq, Debug)]
enum MarkerKind {
    Bullet {
        symbol: char,
        weak: bool,
    },
    Number {
        open: Option<char>,
        close: char,
        /// What it can be read as: "i." is a letter and a Roman numeral.
        readings: Vec<(NumberFormat, u32)>,
    },
}

/// The marker `line` opens with, if there is something to read behind it.
fn read_marker(line: &TextSeg) -> Option<Marker> {
    if line.vertical {
        return None;
    }
    let text = line.plain.as_str();
    let first = text.chars().next()?;
    let (kind, end) = if is_bullet(first) || is_weak_bullet(first) || is_typewriter_bullet(line) {
        (
            MarkerKind::Bullet {
                symbol: first,
                weak: !is_bullet(first),
            },
            first.len_utf8(),
        )
    } else {
        read_number(text)?
    };
    let rest = text[end..].trim_start_matches(char::is_whitespace);
    let spaced = rest.len() < text.len() - end;
    let next = rest.chars().next()?;
    let behind_fits = match &kind {
        // "• Home • News" is a line of its own kind, not an item.
        MarkerKind::Bullet {
            symbol,
            weak: false,
        } => !rest.contains(*symbol),
        // "- 5" is a number, "- - -" a rule.
        MarkerKind::Bullet { weak: true, .. } => {
            spaced && (next.is_alphabetic() || matches!(next, '"' | '“' | '‘' | '(' | '「' | '《'))
        }
        // "3.5 times" and "3．5 倍" are amounts, "e.g." is a word; Chinese needs no space.
        MarkerKind::Number { close, .. } => {
            (spaced || is_wide(next) || is_wide(*close)) && (spaced || !next.is_numeric())
        }
    };
    (behind_fits && rest.chars().any(char::is_alphabetic)).then_some(Marker {
        kind,
        len: text.len() - rest.len(),
        spaced,
    })
}

/// Whether the line opens with the bullet Word's second level has: an "o" of the typewriter font
/// in front of text in another one.
fn is_typewriter_bullet(line: &TextSeg) -> bool {
    line.plain.starts_with("o ")
        && line.spans.len() > 1
        && line.spans[0].text.trim_end() == "o"
        && line.spans[0].style.family == Family::Mono
        && line.spans[1..]
            .iter()
            .all(|span| span.style.family != Family::Mono)
}

/// "1.", "(1)", "1、", "a)", "iv.", "一、" or "（一）" at the start of `text`, and the bytes it takes.
fn read_number(text: &str) -> Option<(MarkerKind, usize)> {
    let open = text.chars().next().filter(|c| matches!(c, '(' | '（'));
    let from = open.map_or(0, char::len_utf8);
    // The longest number is 八十八, nine bytes, or xxxviii.
    let (at, close) = text[from..]
        .char_indices()
        .take(8)
        .find(|(_, c)| matches!(c, '.' | ')' | '、' | '．' | '）'))?;
    let closes = match open {
        Some('(') => close == ')',
        Some(_) => close == '）',
        None => true,
    };
    let number = &text[from..from + at];
    let readings: Vec<_> = NumberFormat::ALL
        .into_iter()
        .filter_map(|format| format.read(number).map(|value| (format, value)))
        .collect();
    (closes && !readings.is_empty()).then_some((
        MarkerKind::Number {
            open,
            close,
            readings,
        },
        from + at + close.len_utf8(),
    ))
}

/// Whether `line` opens like an item of a list.
pub(super) fn is_item(line: &TextSeg) -> bool {
    read_marker(line).is_some()
}

/// Puts a bullet or number that stands apart from its text in front of it again, so that a list is
/// not taken for a table of two columns. Only where the row is nothing but the two and another row
/// goes on with the list; a round bullet needs neither, for it is never a column of its own.
pub(super) fn join_markers(segs: &mut Vec<TextSeg>) {
    let mut order: Vec<usize> = (0..segs.len()).filter(|&at| !segs[at].vertical).collect();
    order.sort_by(|&a, &b| {
        segs[a]
            .baseline_y
            .total_cmp(&segs[b].baseline_y)
            .then(segs[a].x0.total_cmp(&segs[b].x0))
    });
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for at in order {
        match rows.last_mut() {
            Some(row)
                if (segs[row[0]].baseline_y - segs[at].baseline_y).abs()
                    <= segs[at].size_pt * 0.45 =>
            {
                row.push(at);
            }
            _ => rows.push(vec![at]),
        }
    }

    // The marker, the text it belongs to, and the line the two make.
    let mut pairs: Vec<(usize, usize, TextSeg, bool)> = Vec::new();
    for row in &mut rows {
        row.sort_by(|&a, &b| segs[a].x0.total_cmp(&segs[b].x0));
        for two in row.windows(2) {
            let (marker, text) = (&segs[two[0]], &segs[two[1]]);
            let gap = text.x0 - marker.x1;
            if !(-2.0..=MAX_MARKER_GAP_PT).contains(&gap)
                || text.vertical
                || marker.plain.chars().nth(8).is_some()
            {
                continue;
            }
            let mut joined = marker.clone();
            joined.append(text.clone(), true);
            let sure = marker.plain.chars().all(is_bullet);
            // The marker is all there is of the first piece.
            if read_marker(&joined).is_some_and(|found| found.len == marker.plain.len() + 1)
                && (sure || row.len() == 2)
            {
                pairs.push((two[0], two[1], joined, sure));
            }
        }
    }
    let goes_on = |a: &TextSeg, b: &TextSeg| {
        same_place(a, b, [a.first_gap, b.first_gap])
            && match (read_marker(a), read_marker(b)) {
                (Some(a), Some(b)) => next_reading(&a.kind, &b.kind).is_some(),
                _ => false,
            }
    };
    let kept: Vec<bool> = (0..pairs.len())
        .map(|at| {
            pairs[at].3
                || (at > 0 && goes_on(&pairs[at - 1].2, &pairs[at].2))
                || (at + 1 < pairs.len() && goes_on(&pairs[at].2, &pairs[at + 1].2))
        })
        .collect();

    let mut gone = vec![false; segs.len()];
    for ((marker, text, joined, _), _) in pairs.into_iter().zip(kept).filter(|(_, kept)| *kept) {
        if !gone[marker] && !gone[text] {
            gone[marker] = true;
            segs[text] = joined;
        }
    }
    let mut at = 0;
    segs.retain(|_| {
        at += 1;
        !gone[at - 1]
    });
}

/// Whether the markers of two lines are of one kind and the second goes on from the first: the
/// marker both are then, with the readings left. A bullet goes on from the same bullet.
fn next_reading(before: &MarkerKind, after: &MarkerKind) -> Option<MarkerKind> {
    match (before, after) {
        (MarkerKind::Bullet { symbol, .. }, MarkerKind::Bullet { symbol: other, .. }) => {
            (symbol == other).then(|| after.clone())
        }
        (
            MarkerKind::Number {
                open,
                close,
                readings,
            },
            MarkerKind::Number {
                open: other_open,
                close: other_close,
                readings: others,
            },
        ) => {
            let left: Vec<_> = readings
                .iter()
                .map(|&(format, value)| (format, value + 1))
                .filter(|reading| others.contains(reading))
                .collect();
            (open == other_open && close == other_close && !left.is_empty()).then_some(
                MarkerKind::Number {
                    open: *open,
                    close: *close,
                    readings: left,
                },
            )
        }
        _ => None,
    }
}

/// Where the marker of an item ends and its text begins, if there is a space between them: only
/// then is the first space of the line that one.
fn gap_behind(line: &TextSeg, marker: &Marker) -> Option<(f32, f32)> {
    line.first_gap.filter(|_| marker.spaced)
}

/// Whether two items stand at the same place: their markers begin there, or their texts do (the
/// numbers 9 and 10 may be aligned on the right). `gaps` are what is behind their markers.
fn same_place(a: &TextSeg, b: &TextSeg, gaps: [Option<(f32, f32)>; 2]) -> bool {
    let near = |x: f32, y: f32| (x - y).abs() <= b.size_pt * 0.35;
    near(a.x0, b.x0) || matches!(gaps, [Some((_, x)), Some((_, y))] if near(x, y))
}

/// What a line is to a list.
pub(super) enum LineRole {
    /// Nothing: a line like any other.
    Plain,
    /// The first line of an item.
    Item(ListItem),
    /// A further line of the item above it.
    Wrapped,
}

/// A paragraph that is an item of a list.
#[derive(Clone)]
pub(super) struct ListItem {
    list: Rc<List>,
    /// The bytes of the paragraph's text Word writes itself.
    marker_len: usize,
}

/// One list, as Word is told to show it. Every run of numbers is one of its own.
struct List {
    def: ListDef,
    /// Its number in `word/numbering.xml`, once an item of it is written; none if there were
    /// already `MAX_LISTS`.
    num_id: OnceCell<Option<usize>>,
}

#[derive(Clone, PartialEq)]
struct ListDef {
    level: usize,
    kind: DefKind,
    style: Style,
    behind: Behind,
    /// Where the text begins and how far left of it the marker hangs (right of it if negative), in
    /// twips from the edge of the column.
    left: i64,
    hanging: i64,
}

#[derive(Clone, PartialEq)]
enum DefKind {
    Bullet(char),
    Number {
        format: NumberFormat,
        open: Option<char>,
        close: char,
        start: u32,
    },
}

/// What comes between the marker and the text (`w:suff`).
#[derive(Clone, Copy, PartialEq)]
enum Behind {
    Tab,
    Space,
    Nothing,
}

/// The first line of an item while a list is being read.
struct ItemLine {
    /// Which line it is.
    at: usize,
    marker_len: usize,
    /// Where the marker ends and the text begins, if there is a space between them.
    gap: Option<(f32, f32)>,
}

/// A list while its lines are being read.
struct Run {
    kind: MarkerKind,
    start: Vec<(NumberFormat, u32)>,
    items: Vec<ItemLine>,
    /// Lines of its items that follow their first.
    wrapped: Vec<usize>,
    /// Where the second line of an item begins.
    wrap_x0: Option<f32>,
    parent: Option<usize>,
    /// The line above the first item breaks off in the middle of a sentence.
    in_running_text: bool,
}

impl Run {
    /// Enough of it to be sure: one round bullet; two of what may also be a dash or an amount; one
    /// more where the first of them may be a line of the text above.
    fn is_list(&self) -> bool {
        let sure = matches!(self.kind, MarkerKind::Bullet { weak: false, .. });
        let least = if sure { 1 } else { 2 } + usize::from(self.in_running_text);
        self.items.len() >= least
    }
}

/// Whether `line` can be the next line of the paragraph `prev` is in, by its size, weight and
/// distance.
pub(super) fn follows(prev: &TextSeg, line: &TextSeg) -> bool {
    let down = line.baseline_y - prev.baseline_y;
    let bold = |seg: &TextSeg| seg.spans.iter().all(|span| span.style.bold);
    down > 0.0
        && down <= line.size_pt * 1.65
        && (line.size_pt - prev.size_pt).abs() <= 0.9
        && bold(prev) == bold(line)
}

/// What each of `lines`, in reading order and in a column from `col_x0` to `col_x1`, is to a list.
pub(super) fn line_roles(lines: &[TextSeg], col_x0: f32, col_x1: f32) -> Vec<LineRole> {
    // A line that breaks off here did so because the column ended.
    let full = |line: &TextSeg| line.x1 >= col_x0 + (col_x1 - col_x0) * 0.65;

    let mut runs: Vec<Run> = Vec::new();
    // The lists the last line is in, the outermost first.
    let mut open: Vec<usize> = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let prev = at.checked_sub(1).map(|before| &lines[before]);
        let near = line.size_pt * 0.9;
        if let Some(marker) = read_marker(line) {
            let item = ItemLine {
                at,
                marker_len: marker.len,
                gap: gap_behind(line, &marker),
            };
            // The innermost open list this item is the next of.
            let goes_on = open.iter().enumerate().rev().find_map(|(depth, &run)| {
                let last = runs[run].items.last()?;
                same_place(&lines[last.at], line, [last.gap, item.gap])
                    .then(|| next_reading(&runs[run].kind, &marker.kind))
                    .flatten()
                    .map(|kind| (depth, run, kind))
            });
            if let Some((depth, run, kind)) = goes_on {
                open.truncate(depth + 1);
                runs[run].kind = kind;
                runs[run].items.push(item);
                continue;
            }
            while let Some(&run) = open.last()
                && line.x0 <= lines[runs[run].items[0].at].x0 + line.size_pt * 0.35
            {
                open.pop();
            }
            let in_running_text = prev.is_some_and(|prev| {
                follows(prev, line)
                    && (prev.x0 - line.x0).abs() <= near
                    && full(prev)
                    && !prev
                        .plain
                        .trim_end()
                        .ends_with(['.', ':', ';', '!', '?', '。', '：', '；', '！', '？', '…'])
            });
            open.push(runs.len());
            runs.push(Run {
                start: match &marker.kind {
                    MarkerKind::Number { readings, .. } => readings.clone(),
                    MarkerKind::Bullet { .. } => Vec::new(),
                },
                kind: marker.kind,
                items: vec![item],
                wrapped: Vec::new(),
                wrap_x0: None,
                parent: open.len().checked_sub(2).map(|outer| open[outer]),
                in_running_text,
            });
            continue;
        }

        let (Some(&run), Some(prev)) = (open.last(), prev) else {
            continue;
        };
        let ItemLine { at: item, gap, .. } = *runs[run].items.last().expect("a run has an item");
        let in_item = item + 1 == at || runs[run].wrapped.last() == Some(&(at - 1));
        let first = &lines[item];
        let text_x0 = gap.map(|(_, x0)| x0);
        let begins_there = if item + 1 == at {
            let hangs = text_x0.is_some_and(|x0| (line.x0 - x0).abs() <= near)
                || (text_x0.is_none()
                    && line.x0 > first.x0
                    && line.x0 <= first.x0 + line.size_pt * 4.0);
            // Under the marker, or at the margin when the marker itself is indented.
            let flush = line.x0 <= first.x0 + near
                && line.x0 >= first.x0 - line.size_pt * 4.5
                && full(prev);
            hangs || flush
        } else {
            (line.x0 - prev.x0).abs() <= near
        };
        if in_item && begins_there && follows(prev, line) {
            runs[run].wrapped.push(at);
            runs[run].wrap_x0.get_or_insert(line.x0);
            continue;
        }
        // A paragraph under the text of an item is part of it; one further left ends the list.
        while let Some(&run) = open.last() {
            let ItemLine { at: item, gap, .. } = runs[run].items[0];
            let first = &lines[item];
            let inside = gap.map_or(first.x0 + line.size_pt, |(_, x0)| x0 - near);
            if line.x0 > inside.max(first.x0 + line.size_pt * 0.35) {
                break;
            }
            open.pop();
        }
    }

    let level = |mut run: usize| {
        let mut level = 0;
        while let Some(outer) = runs[run].parent {
            level += usize::from(runs[outer].is_list());
            run = outer;
        }
        level
    };
    let mut roles: Vec<LineRole> = lines.iter().map(|_| LineRole::Plain).collect();
    for (number, run) in runs.iter().enumerate().filter(|(_, run)| run.is_list()) {
        let level = level(number);
        if level >= MAX_LIST_LEVELS {
            return lines.iter().map(|_| LineRole::Plain).collect();
        }
        let list = Rc::new(List {
            def: definition(run, lines, level, col_x0),
            num_id: OnceCell::new(),
        });
        for item in &run.items {
            roles[item.at] = LineRole::Item(ListItem {
                list: Rc::clone(&list),
                marker_len: item.marker_len,
            });
        }
        for &at in &run.wrapped {
            roles[at] = LineRole::Wrapped;
        }
    }
    roles
}

/// Twentieths of a point, of a distance that may be 0 or to the left.
fn signed_twips(points: f32) -> i64 {
    (f64::from(points) * 20.0)
        .round()
        .clamp(-31_680.0, 31_680.0) as i64
}

/// How Word is to show the list `run`.
fn definition(run: &Run, lines: &[TextSeg], level: usize, col_x0: f32) -> ListDef {
    let first = &lines[run.items[0].at];
    let marker_x0 = run
        .items
        .iter()
        .map(|item| lines[item.at].x0)
        .fold(first.x0, f32::min);
    let kind = match &run.kind {
        MarkerKind::Bullet { symbol, .. } => DefKind::Bullet(*symbol),
        MarkerKind::Number {
            open,
            close,
            readings,
        } => {
            // Two items leave one reading: no two formats count on alike.
            let format = readings[0].0;
            let start = run
                .start
                .iter()
                .find(|(other, _)| *other == format)
                .map_or(1, |&(_, value)| value);
            DefKind::Number {
                format,
                open: *open,
                close: *close,
                start,
            }
        }
    };
    // The text hangs on a tab where it is further away than a space, or where the next line of an
    // item begins under it; not if a longer marker (10. after 9.) would run past that place.
    let gap = run.items[0].gap;
    let text_x0 = gap.map(|(_, x0)| x0);
    let near = first.size_pt * 0.35;
    let hangs = gap.is_some_and(|(marker_x1, x0)| {
        let apart = x0 - marker_x1 > first.size_pt * 0.6;
        let above = run.wrap_x0.is_some_and(|wrap| (wrap - x0).abs() <= near);
        (apart || above)
            && run
                .items
                .iter()
                .all(|item| item.gap.is_none_or(|(marker_x1, _)| marker_x1 < x0))
    });
    let behind = if hangs {
        Behind::Tab
    } else if run.items.iter().all(|item| item.gap.is_none()) {
        Behind::Nothing
    } else {
        Behind::Space
    };
    let left_x0 = match (hangs, text_x0) {
        (true, Some(x0)) => x0,
        _ => run.wrap_x0.unwrap_or(marker_x0),
    };
    let left = signed_twips(left_x0 - col_x0).max(0);
    let mut style = first.spans[0].style;
    if matches!(kind, DefKind::Bullet(symbol) if is_wingding(symbol)) {
        style.family = Family::Wingdings;
    }
    ListDef {
        level,
        kind,
        style,
        behind,
        left,
        hanging: left - signed_twips(marker_x0 - col_x0).max(0),
    }
}

impl ListItem {
    /// The bytes of the paragraph's text that Word writes itself.
    pub(super) fn marker_len(&self) -> usize {
        self.marker_len
    }

    pub(super) fn level(&self) -> usize {
        self.list.def.level
    }
}

/// The lists written so far: what `word/numbering.xml` holds.
#[derive(Default)]
pub(super) struct Numbering {
    defs: Vec<ListDef>,
}

impl Numbering {
    pub(super) fn is_empty(&self) -> bool {
        self.defs.is_empty()
    }

    /// The number of the list `item` is in (`w:numId`), or nothing if there are too many already.
    pub(super) fn id(&mut self, item: &ListItem) -> Option<usize> {
        *item.list.num_id.get_or_init(|| {
            let def = &item.list.def;
            // Lists with the same bullet are one: there is nothing to count.
            let same = matches!(def.kind, DefKind::Bullet(_))
                .then(|| self.defs.iter().position(|other| other == def))
                .flatten();
            match same {
                Some(at) => Some(at + 1),
                None if self.defs.len() < MAX_LISTS => {
                    self.defs.push(def.clone());
                    Some(self.defs.len())
                }
                None => None,
            }
        })
    }

    /// `word/numbering.xml`. Every list has a definition of its own (`w:abstractNum`), so what one
    /// shows does not depend on another.
    pub(super) fn xml(&self) -> String {
        let mut xml = String::from(XML_HEADER);
        xml.push_str(
            "<w:numbering xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
        );
        for (at, def) in self.defs.iter().enumerate() {
            let _ = write!(
                xml,
                "<w:abstractNum w:abstractNumId=\"{at}\"><w:multiLevelType w:val=\"hybridMultilevel\"/>"
            );
            // All nine levels, for the reader who moves an item in or out; it uses one of them.
            for level in 0..MAX_LIST_LEVELS {
                write_level(def, level, &mut xml);
            }
            xml.push_str("</w:abstractNum>");
        }
        for at in 0..self.defs.len() {
            let _ = write!(
                xml,
                "<w:num w:numId=\"{}\"><w:abstractNumId w:val=\"{at}\"/></w:num>",
                at + 1
            );
        }
        xml.push_str("</w:numbering>");
        xml
    }
}

/// How far a level is from the next one, in twips: a quarter of an inch, as in Word's own lists.
const LEVEL_INDENT: i64 = 360;

fn write_level(def: &ListDef, level: usize, xml: &mut String) {
    let (format, start) = match def.kind {
        DefKind::Bullet(_) => ("bullet", 1),
        DefKind::Number { format, start, .. } => (
            format.as_ooxml(),
            if level == def.level { start } else { 1 },
        ),
    };
    // In the order the schema asks for: start, format, what is behind it, text, alignment.
    let _ = write!(
        xml,
        "<w:lvl w:ilvl=\"{level}\"><w:start w:val=\"{start}\"/><w:numFmt w:val=\"{format}\"/>"
    );
    match def.behind {
        Behind::Tab => {}
        Behind::Space => xml.push_str("<w:suff w:val=\"space\"/>"),
        Behind::Nothing => xml.push_str("<w:suff w:val=\"nothing\"/>"),
    }
    xml.push_str("<w:lvlText w:val=\"");
    match def.kind {
        DefKind::Bullet(symbol) => escape(symbol.encode_utf8(&mut [0; 4]), xml),
        DefKind::Number { open, close, .. } => {
            xml.extend(open);
            let _ = write!(xml, "%{}", level + 1);
            xml.push(close);
        }
    }
    let shift = (level as i64 - def.level as i64) * LEVEL_INDENT;
    let left = (def.left + shift).max(def.hanging.max(0));
    let _ = write!(
        xml,
        "\"/><w:lvlJc w:val=\"left\"/><w:pPr><w:ind w:left=\"{left}\""
    );
    match def.hanging {
        0 => {}
        hanging @ 1.. => {
            let _ = write!(xml, " w:hanging=\"{hanging}\"");
        }
        hanging => {
            let _ = write!(xml, " w:firstLine=\"{}\"", -hanging);
        }
    }
    xml.push_str("/></w:pPr>");
    write_run_rpr(def.style, xml);
    xml.push_str("</w:lvl>");
}

#[cfg(test)]
mod tests {
    use super::super::layout::StyledSpan;
    use super::*;

    const STYLE: Style = Style {
        family: Family::Sans,
        bold: false,
        italic: false,
        underline: false,
        strike: false,
        color: 0,
        half_points: 22,
    };

    /// A line of 11 points that begins at `x0`, its letters 5.5 points wide.
    fn line(x0: f32, baseline_y: f32, text: &str) -> TextSeg {
        let end = |letters: usize| x0 + 5.5 * letters as f32;
        let space = text.chars().position(char::is_whitespace);
        TextSeg {
            x0,
            y0: baseline_y - 9.0,
            x1: end(text.chars().count()),
            y1: baseline_y + 2.0,
            baseline_y,
            size_pt: 11.0,
            vertical: false,
            spans: vec![StyledSpan {
                style: STYLE,
                text: text.to_owned(),
            }],
            plain: text.to_owned(),
            first_gap: space.map(|at| (end(at), end(at + 1))),
        }
    }

    /// Lines at `(x0, text)`, 20 points apart: too far for one paragraph.
    fn apart(lines: &[(f32, &str)]) -> Vec<TextSeg> {
        (0u8..)
            .zip(lines)
            .map(|(at, (x0, text))| line(*x0, 100.0 + 20.0 * f32::from(at), text))
            .collect()
    }

    /// The lists `lines` make, one entry a line: the list it is an item of, counted from 0.
    fn lists(lines: &[TextSeg]) -> Vec<Option<usize>> {
        let mut seen: Vec<Rc<List>> = Vec::new();
        line_roles(lines, 72.0, 540.0)
            .into_iter()
            .map(|role| {
                let LineRole::Item(item) = role else {
                    return None;
                };
                let at = seen.iter().position(|list| Rc::ptr_eq(list, &item.list));
                Some(at.unwrap_or_else(|| {
                    seen.push(item.list);
                    seen.len() - 1
                }))
            })
            .collect()
    }

    fn first_item(lines: &[TextSeg]) -> ListItem {
        line_roles(lines, 72.0, 540.0)
            .into_iter()
            .find_map(|role| match role {
                LineRole::Item(item) => Some(item),
                _ => None,
            })
            .expect("an item")
    }

    #[test]
    fn a_number_is_read_only_where_word_shows_it_the_same() {
        use NumberFormat::*;
        for (format, number, text) in [
            (Decimal, 1, "1"),
            (Decimal, 999, "999"),
            (LowerLetter, 26, "z"),
            (UpperLetter, 3, "C"),
            (LowerRoman, 4, "iv"),
            (LowerRoman, 39, "xxxix"),
            (UpperRoman, 14, "XIV"),
            (Chinese, 10, "十"),
            (Chinese, 11, "十一"),
            (Chinese, 20, "二十"),
            (Chinese, 99, "九十九"),
        ] {
            assert_eq!(format.show(number).as_deref(), Some(text));
            assert_eq!(format.read(text), Some(number), "{text}");
        }
        for (format, text) in [
            (Decimal, "0"),
            (Decimal, "01"),
            (Decimal, "+1"),
            (Decimal, "1000"),
            (Decimal, "2026"),
            (LowerLetter, "aa"),
            (LowerRoman, "iiii"),
            (LowerRoman, "xl"),
            (Chinese, "一十"),
            (Chinese, "百"),
        ] {
            assert_eq!(format.read(text), None, "{text}");
        }
    }

    #[test]
    fn lines_that_only_look_like_items_stay_text() {
        for lines in [
            // Years, and amounts.
            &["2026. The first release", "2027. The second one"][..],
            &["3.5 times the load", "4.5 times the load"],
            &["3.5 倍的負載", "4.5 倍的負載"],
            &["3．5 倍的負載", "4．5 倍的負載"],
            &["1.1 Scope", "1.2 Terms"],
            // One number, one dash.
            &["1. The only point"],
            &["- a dash", "and more text"],
            // Numbers that do not go on, or not in the same way.
            &["1. The first point", "3. The third point"],
            &["2. The second point", "1. The first point"],
            &["1. The first point", "2) The second point"],
            &["1. The first point", "(2) The second point"],
            &["01. The first point", "02. The second point"],
            &["a. The first point", "c. The third point"],
            // Negative amounts, rules, and a line of links.
            &["- 5 degrees", "- 6 degrees"],
            &["* * *", "* * *"],
            &["- - - - -", "- - - - -"],
            &["• Home • News • About"],
            // Words with a full stop, and boxes to tick.
            &["e.g. this one", "f.i. that one"],
            &["□ 同意", "□ 不同意"],
            // Nothing behind the marker.
            &["1.", "2."],
            &["•"],
        ] {
            let placed: Vec<_> = lines.iter().map(|text| (72.0, *text)).collect();
            assert!(
                lists(&apart(&placed)).iter().all(Option::is_none),
                "{lines:?}"
            );
        }
        // Numbers that go on, but not under one another.
        assert_eq!(
            lists(&apart(&[(72.0, "1. The first"), (200.0, "2. The second")])),
            [None, None]
        );
    }

    #[test]
    fn items_that_go_on_from_one_another_are_one_list_that_shows_what_the_page_did() {
        for (lines, format, start, text) in [
            (&["1. One", "2. Two", "3. Three"][..], "decimal", 1, "%1."),
            (&["7) Seven", "8) Eight"], "decimal", 7, "%1)"),
            (&["(1) 甲方", "(2) 乙方"], "decimal", 1, "(%1)"),
            (&["1、甲方", "2、乙方"], "decimal", 1, "%1、"),
            (&["a) One", "b) Two"], "lowerLetter", 1, "%1)"),
            (&["B. Two", "C. Three"], "upperLetter", 2, "%1."),
            (&["i. One", "ii. Two"], "lowerRoman", 1, "%1."),
            // The i is a letter here: what follows says so.
            (&["h. Eight", "i. Nine", "j. Ten"], "lowerLetter", 8, "%1."),
            (&["i. Nine", "j. Ten"], "lowerLetter", 9, "%1."),
            (&["IV. Four", "V. Five"], "upperRoman", 4, "%1."),
            (
                &["一、甲方", "二、乙方"],
                "taiwaneseCountingThousand",
                1,
                "%1、",
            ),
            (
                &["（九）甲方", "（十）乙方"],
                "taiwaneseCountingThousand",
                9,
                "（%1）",
            ),
            (&["• One", "• Two"], "bullet", 1, "•"),
            (&["- One", "- Two"], "bullet", 1, "-"),
            (&["\u{F0B7} One"], "bullet", 1, "\u{F0B7}"),
            (&["\u{F0A7} One"], "bullet", 1, "\u{F0A7}"),
        ] {
            let placed: Vec<_> = lines.iter().map(|text| (72.0, *text)).collect();
            let lines = apart(&placed);
            assert_eq!(lists(&lines), vec![Some(0); lines.len()], "{placed:?}");
            let mut numbering = Numbering::default();
            assert_eq!(numbering.id(&first_item(&lines)), Some(1));
            let xml = numbering.xml();
            let level = format!(
                "<w:lvl w:ilvl=\"0\"><w:start w:val=\"{start}\"/><w:numFmt w:val=\"{format}\"/>"
            );
            assert!(xml.contains(&level), "{placed:?}: {xml}");
            assert!(
                xml.contains(&format!("<w:lvlText w:val=\"{text}\"/>")),
                "{placed:?}: {xml}"
            );
        }
    }

    #[test]
    fn the_text_hangs_where_it_began_on_the_page() {
        let level = |lines: &[TextSeg]| {
            let mut numbering = Numbering::default();
            numbering.id(&first_item(lines));
            let xml = numbering.xml();
            xml.split("</w:lvl>").next().unwrap().to_owned()
        };
        // One space, and no second line: a space again.
        let xml = level(&apart(&[(72.0, "1. One"), (72.0, "2. Two")]));
        assert!(xml.contains("<w:suff w:val=\"space\"/>"), "{xml}");
        assert!(xml.contains("<w:ind w:left=\"0\"/>"), "{xml}");
        // The second line begins under the text: a tab to there.
        let mut wrapped = apart(&[(72.0, "1. One"), (72.0, "2. Two")]);
        wrapped.insert(1, line(88.5, 112.0, "goes on here"));
        let xml = level(&wrapped);
        assert!(!xml.contains("<w:suff "), "{xml}");
        assert!(
            xml.contains("<w:ind w:left=\"330\" w:hanging=\"330\"/>"),
            "{xml}"
        );
        // Nothing behind the number: the space in the text is not the one behind it.
        let xml = level(&apart(&[(72.0, "1、甲方 A B"), (72.0, "2、乙方 C D")]));
        assert!(xml.contains("<w:suff w:val=\"nothing\"/>"), "{xml}");
    }

    #[test]
    fn the_bullets_of_wingdings_are_in_that_font() {
        let fonts = |text: &str| {
            let mut numbering = Numbering::default();
            numbering.id(&first_item(&[line(72.0, 100.0, text)]));
            numbering.xml().contains("w:ascii=\"Wingdings\"")
        };
        assert!(fonts("\u{F0A7} One"));
        assert!(!fonts("\u{F0B7} One"), "Symbol has this one");
        assert!(!fonts("▪ One"));
    }

    #[test]
    fn a_number_that_begins_a_line_of_running_text_is_no_item() {
        let long = "The committee kept the wording of the whole paragraph and struck out section";
        let text = |second: &str| {
            vec![
                line(72.0, 100.0, long),
                line(72.0, 114.0, second),
                line(
                    72.0,
                    128.0,
                    "2. And this line happens to begin with the next one.",
                ),
            ]
        };
        assert_eq!(lists(&text("1. The rest of it stays.")), [None, None, None]);
        // A third number in a row is no accident any more.
        let mut three = text("1. The rest of it stays.");
        three.push(line(72.0, 142.0, "3. And one more."));
        assert_eq!(lists(&three), [None, Some(0), Some(0), Some(0)]);
        // Nor is a number after the end of a sentence.
        let mut after_stop = text("1. The rest of it stays.");
        after_stop[0] = line(72.0, 100.0, &format!("{long}:"));
        assert_eq!(lists(&after_stop), [None, Some(0), Some(0)]);
    }

    #[test]
    fn a_line_at_the_margin_ends_a_list_and_one_under_the_text_does_not() {
        let list = |x0: f32| {
            apart(&[
                (72.0, "1. The first point"),
                (x0, "A paragraph of its own"),
                (72.0, "2. The second point"),
            ])
        };
        assert_eq!(lists(&list(88.5)), [Some(0), None, Some(0)]);
        assert_eq!(lists(&list(72.0)), [None, None, None]);
        // Two lists of one format one after the other each begin at their own first number.
        assert_eq!(
            lists(&apart(&[
                (72.0, "1. One"),
                (72.0, "2. Two"),
                (72.0, "1. One again"),
                (72.0, "2. Two again"),
            ])),
            [Some(0), Some(0), Some(1), Some(1)]
        );
    }

    #[test]
    fn a_list_has_as_many_levels_as_word_and_one_deeper_stays_text() {
        let nested = |levels: usize| {
            let lines: Vec<_> = (0..levels)
                .map(|level| (72.0 + 12.0 * level as f32, "• An item"))
                .collect();
            line_roles(&apart(&lines), 72.0, 540.0)
        };
        let deepest: Vec<_> = nested(MAX_LIST_LEVELS)
            .into_iter()
            .map(|role| match role {
                LineRole::Item(item) => item.level(),
                _ => panic!("every line is an item"),
            })
            .collect();
        assert_eq!(deepest, (0..MAX_LIST_LEVELS).collect::<Vec<_>>());
        assert!(
            nested(MAX_LIST_LEVELS + 1)
                .iter()
                .all(|role| matches!(role, LineRole::Plain))
        );
    }

    #[test]
    fn a_list_that_goes_on_after_a_nested_one_is_still_the_same() {
        assert_eq!(
            lists(&apart(&[
                (72.0, "1. One"),
                (90.0, "a. Under one"),
                (90.0, "b. Under one, too"),
                (72.0, "2. Two"),
                (90.0, "a. Under two"),
                (90.0, "b. Under two, too"),
            ])),
            [Some(0), Some(1), Some(1), Some(0), Some(2), Some(2)]
        );
    }

    #[test]
    fn there_are_at_most_so_many_lists_and_a_bullet_needs_only_one() {
        let numbers = apart(&[(72.0, "1. One"), (72.0, "2. Two")]);
        let bullets = apart(&[(72.0, "• One")]);
        let mut numbering = Numbering::default();
        assert_eq!(numbering.id(&first_item(&bullets)), Some(1));
        for number in 2..=MAX_LISTS {
            assert_eq!(numbering.id(&first_item(&numbers)), Some(number));
        }
        let over = first_item(&numbers);
        assert_eq!(numbering.id(&over), None);
        assert_eq!(numbering.id(&over), None, "the whole list stays text");
        assert_eq!(numbering.id(&first_item(&bullets)), Some(1));
        assert_eq!(numbering.xml().matches("<w:num ").count(), MAX_LISTS);
    }

    #[test]
    fn a_marker_apart_from_its_text_is_joined_only_if_the_list_goes_on() {
        let joined = |rows: &[&[(f32, &str)]]| {
            let mut segs = Vec::new();
            for (at, row) in (0u8..).zip(rows) {
                for (x0, text) in *row {
                    segs.push(line(*x0, 100.0 + 20.0 * f32::from(at), text));
                }
            }
            join_markers(&mut segs);
            segs.into_iter().map(|seg| seg.plain).collect::<Vec<_>>()
        };
        assert_eq!(
            joined(&[
                &[(72.0, "1."), (92.0, "One")],
                &[(72.0, "2."), (92.0, "Two")]
            ]),
            ["1. One", "2. Two"]
        );
        assert_eq!(joined(&[&[(72.0, "•"), (92.0, "One")]]), ["• One"]);
        // One number alone, a column too far away, and a table of three columns.
        assert_eq!(joined(&[&[(72.0, "1."), (92.0, "One")]]), ["1.", "One"]);
        assert_eq!(
            joined(&[
                &[(72.0, "1."), (140.0, "One")],
                &[(72.0, "2."), (140.0, "Two")]
            ]),
            ["1.", "One", "2.", "Two"]
        );
        assert_eq!(
            joined(&[
                &[(72.0, "1."), (92.0, "One"), (200.0, "10")],
                &[(72.0, "2."), (92.0, "Two"), (200.0, "20")]
            ]),
            ["1.", "One", "10", "2.", "Two", "20"]
        );
    }
}
