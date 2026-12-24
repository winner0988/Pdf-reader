//! File names made of text from an untrusted PDF: an attachment's name (B3-20, ADR 0025) and a
//! bookmark's title (B11-01, docs/architecture/split.md).
//!
//! The text may hold a path, control characters, bidirectional overrides (U+202E can make
//! "exe.txt" read as "txt.exe"), characters Windows does not allow, or a device name.

use crate::text::is_invisible_format;

/// Characters Windows does not allow in a file name.
fn is_windows_prohibited(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Whether `stem` (the name before its first dot) is a Windows device name: `CON`, `PRN`, `AUX`,
/// `NUL`, `CONIN$`, `CONOUT$`, and `COM`/`LPT` with a digit from 0 to 9 or a superscript 1 to 3.
/// Windows ignores spaces after the device name, so they are too.
pub fn is_reserved_device_name(stem: &str) -> bool {
    let upper = stem.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let (Some(prefix), Some(number)) = (upper.get(..3), upper.get(3..)) else {
        return false;
    };
    matches!(prefix, "COM" | "LPT")
        && (matches!(number, "¹" | "²" | "³")
            || (number.len() == 1 && number.as_bytes()[0].is_ascii_digit()))
}

/// Makes `text` something Windows takes as a file name, of any length:
/// 1. control characters, invisible formatting characters (bidirectional controls, marks,
///    zero-width characters) and characters Windows does not allow are removed;
/// 2. dots and spaces at the end are removed;
/// 3. a device name (`CON`, `NUL`, `COM1`…) gets `_` in front.
///
/// Empty when nothing is left.
pub(crate) fn file_name_text(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|&c| !(c.is_control() || is_invisible_format(c) || is_windows_prohibited(c)))
        .collect();
    let mut name = kept.trim_end_matches(['.', ' ']).to_owned();
    if is_reserved_device_name(name.split('.').next().unwrap_or("")) {
        name.insert(0, '_');
    }
    name
}

/// A bookmark's title as part of a file name (B11-01), at most `max_bytes` long: what
/// [`file_name_text`] makes of it, with `-` for the path separators, since a title may well have
/// them ("2026/12/25", "input/output") and is no path. Empty when nothing is left.
pub fn title_in_file_name(title: &str, max_bytes: usize) -> String {
    let mut name = file_name_text(&title.replace(['/', '\\'], "-"));
    let mut end = max_bytes.min(name.len());
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    name.truncate(end);
    name.trim().trim_end_matches(['.', ' ']).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_becomes_part_of_a_file_name_and_never_a_path() {
        let name = |title: &str| title_in_file_name(title, 120);
        assert_eq!(name("第一章 緒論"), "第一章 緒論");
        assert_eq!(name("1.2 Scope"), "1.2 Scope");
        assert_eq!(name("Input/Output"), "Input-Output");
        assert_eq!(name("2026/12/25"), "2026-12-25");
        assert_eq!(name(r"..\..\Windows\evil"), "..-..-Windows-evil");
        assert_eq!(name(r"C:\Users"), "C-Users");
        assert_eq!(name("What? \"This\" <b>|*:"), "What This b");
        // Nothing invisible or bidirectional is left, nor what Windows drops from the end.
        assert_eq!(
            name("gpj\u{202E}\u{2066}a\u{200B}\u{FEFF}b\r\n\t"),
            "gpjab"
        );
        assert_eq!(name("The end. . ."), "The end");
        for (title, expected) in [
            ("CON", "_CON"),
            ("nul", "_nul"),
            ("Com1.txt", "_Com1.txt"),
            ("CO\u{200B}N ", "_CON"),
            ("Contents", "Contents"),
        ] {
            assert_eq!(name(title), expected);
        }
        for nothing in ["", "   ", "...", "?*", "\u{202E}\u{200B}"] {
            assert_eq!(name(nothing), "", "{nothing:?}");
        }
    }

    #[test]
    fn a_long_title_is_cut_at_a_character_and_ends_as_a_name_may() {
        assert_eq!(title_in_file_name(&"字".repeat(100), 20), "字".repeat(6));
        assert_eq!(title_in_file_name("abc. def", 5), "abc");
        assert_eq!(title_in_file_name("abc", 3), "abc");
        assert_eq!(title_in_file_name("字", 2), "");
    }
}
