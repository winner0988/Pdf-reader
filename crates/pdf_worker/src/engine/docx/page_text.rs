//! The letters of a page and how they look, for the export that keeps the layout (#943).
//!
//! MuPDF finds what is underlined, struck through or printed twice to look bold only when it
//! collects styles (`COLLECT_STYLES`). It then leaves out every letter that has the same letter
//! of the same font at its place already, wherever on the page that one is. For a word printed
//! twice this is right. Of two different texts over one another it takes single letters out of the
//! second ("AlphaZeroKeep" was read as "A phaZ roKeep"). It also reads the text that stands for a
//! drawing (`/ActualText`), which is not on the page.
//!
//! So the page is read both ways, and the letters are compared: they have the same places in both.

use std::collections::HashMap;

use mupdf::text_page::TextBlockType;
use mupdf::{Page, TextChar, TextCharFlags, TextPage, TextPageFlags};

use super::is_wide;
use crate::engine::EngineError;

/// How a letter looks, or `None` for one that is not written.
pub(super) type Look = Option<TextCharFlags>;

/// The text of `page`, and the look of each letter of its text blocks in the order in which they
/// come.
pub(super) fn read(page: &Page) -> Result<(TextPage, Vec<Look>), EngineError> {
    let plain = page.to_text_page(TextPageFlags::PRESERVE_IMAGES)?;
    let styled =
        page.to_text_page(TextPageFlags::PRESERVE_IMAGES | TextPageFlags::COLLECT_STYLES)?;
    let mut styles = Letters::of(&styled);
    let lines = lines(&plain, |ch| styles.take(ch));
    if lines.iter().any(|line| has_holes(line)) {
        let looks = lines.iter().flat_map(|line| looks_of(line)).collect();
        return Ok((plain, looks));
    }
    let mut letters = Letters::of(&plain);
    let looks = self::lines(&styled, |ch| letters.take(ch))
        .iter()
        .flatten()
        .map(|letter| (letter.space || letter.other.is_some()).then_some(letter.flags))
        .collect();
    Ok((styled, looks))
}

/// A letter of one reading of the page.
struct Letter {
    flags: TextCharFlags,
    /// Its look in the other reading, where it is there too.
    other: Option<TextCharFlags>,
    /// A space, which says nothing: MuPDF puts some in itself.
    space: bool,
    /// Whether it was drawn on its own, not together with the letter before it.
    starts: bool,
}

/// The lines of `text`, with what `other` has for each letter.
fn lines(text: &TextPage, mut other: impl FnMut(&TextChar) -> Look) -> Vec<Vec<Letter>> {
    let mut lines = Vec::new();
    for block in text.blocks() {
        if block.r#type() != TextBlockType::Text {
            continue;
        }
        for line in block.lines() {
            let mut letters: Vec<Letter> = Vec::new();
            // The letter before, and where it ends.
            let mut before: Option<(char, mupdf::Point)> = None;
            let mut starts = true;
            for ch in line.chars() {
                let c = ch.char().unwrap_or('\u{FFFD}');
                let flags = ch.flags();
                let space = c.is_whitespace();
                let quad = ch.quad();
                if let Some((last, end)) = before
                    && is_wide(last)
                    && is_wide(c)
                {
                    // Chinese has no spaces: a word that was drawn again is a little off.
                    let off = (quad.ul.x - end.x).hypot(quad.ul.y - end.y);
                    starts |= off > ch.size() * 0.01;
                }
                starts |= flags.contains(TextCharFlags::SYNTHETIC);
                letters.push(Letter {
                    flags,
                    other: if space { None } else { other(&ch) },
                    space,
                    starts,
                });
                // A space MuPDF put in is between two pieces, not the first of one.
                starts = flags.contains(TextCharFlags::SYNTHETIC);
                before = Some((c, quad.ur));
            }
            lines.push(letters);
        }
    }
    lines
}

/// Whether the other reading has some letters of a piece of `line` that was drawn at once, and not
/// the others: what was printed twice is missing as a whole.
fn has_holes(line: &[Letter]) -> bool {
    line.chunk_by(|_, next| !next.starts).any(|piece| {
        let there = |letter: &Letter| letter.other.is_some();
        let mut letters = piece.iter().filter(|letter| !letter.space);
        letters
            .next()
            .is_some_and(|first| letters.any(|letter| there(letter) != there(first)))
    })
}

/// The looks of a line of which the other reading, with the styles, may have only some letters.
fn looks_of(line: &[Letter]) -> Vec<Look> {
    let letters = || line.iter().filter(|letter| !letter.space);
    if letters().next().is_some() && letters().all(|letter| letter.other.is_none()) {
        // The whole line was printed again.
        return vec![None; line.len()];
    }
    // One letter alone looks bold when it has another text's letter over it.
    let bold = letters().all(|letter| {
        letter
            .other
            .is_some_and(|styled| styled.contains(TextCharFlags::BOLD))
    });
    let lines = TextCharFlags::UNDERLINE | TextCharFlags::STRIKEOUT;
    let mut styled = letters()
        .find_map(|letter| letter.other)
        .unwrap_or(TextCharFlags::empty());
    line.iter()
        .map(|letter| {
            styled = letter.other.unwrap_or(styled);
            let mut flags = letter.flags | (styled & lines);
            flags.set(
                TextCharFlags::BOLD,
                bold || letter.flags.contains(TextCharFlags::BOLD),
            );
            Some(flags)
        })
        .collect()
}

/// The letters of one reading of a page, by what they are and where.
struct Letters(HashMap<(i32, u32, u32), Vec<TextCharFlags>>);

impl Letters {
    fn of(text: &TextPage) -> Self {
        let mut found: HashMap<_, Vec<_>> = HashMap::new();
        for block in text.blocks() {
            if block.r#type() != TextBlockType::Text {
                continue;
            }
            for line in block.lines() {
                for ch in line.chars() {
                    found.entry(Self::key(&ch)).or_default().push(ch.flags());
                }
            }
        }
        Self(found)
    }

    /// The place is the same number in both readings: both add up the same matrices.
    fn key(ch: &TextChar) -> (i32, u32, u32) {
        let origin = ch.origin();
        let c = ch.char().map_or(-1, |c| c as i32);
        (c, origin.x.to_bits(), origin.y.to_bits())
    }

    /// The look of the letter that is `ch`; each is had once.
    fn take(&mut self, ch: &TextChar) -> Look {
        self.0.get_mut(&Self::key(ch))?.pop()
    }
}
