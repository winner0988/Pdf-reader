//! Edit text (B7-13, #750, ADR 0036, docs/architecture/edit-page-text.md): which installed font
//! sets the new words of a line when the line's own font cannot.
//!
//! The worker says what the line's font is: the name it has in the PDF, and what that name hints
//! (bold, italic, serif, fixed pitch). The fonts installed here are ranked by how close they come:
//! first a font of the same family (the line's font, installed), then one of the families the
//! hints point to. The first few are tried in turn, since the worker refuses a font that lacks a
//! glyph of the words. A font of another family is a substitute, and the editor says so.

use ipc_contract::limits::MAX_PAGE_SIDE_PT;
use ipc_contract::types::{EditableLineFont, ErrorCode, FontId, FontInfo};

/// How many installed fonts are tried for the words of a line before giving up.
pub const MAX_TRIED_FONTS: usize = 3;

/// PDF names of fonts that Windows installs under another family name, as keys
/// ([`family_key`]): the PDF standard fonts, and Chinese fonts whose PDF name is not what
/// Windows calls them.
const ALIASES: &[(&str, &str)] = &[
    ("helvetica", "arial"),
    ("arialunicode", "arial"),
    ("times", "timesnewroman"),
    ("timesroman", "timesnewroman"),
    ("courier", "couriernew"),
    ("dfkaishu", "dfkaisb"),
    ("kaiu", "dfkaisb"),
    ("mingliu", "mingliu"),
    ("pmingliu", "pmingliu"),
    ("msjh", "microsoftjhenghei"),
    ("msjhbd", "microsoftjhenghei"),
];

/// Families to fall back on, as keys, by what the line's font is like: Chinese words, then
/// serif, fixed pitch or sans serif.
const CHINESE_SERIF: &[&str] = &["pmingliu", "mingliu", "microsoftjhenghei"];
const CHINESE_SANS: &[&str] = &["microsoftjhenghei", "microsoftjhengheiui", "pmingliu"];
const SERIF: &[&str] = &["timesnewroman", "georgia", "cambria"];
const MONOSPACED: &[&str] = &["couriernew", "consolas"];
const SANS: &[&str] = &["arial", "segoeui", "calibri"];

/// A family as a key to compare: lowercase, without spaces, hyphens and underscores.
fn key(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, ' ' | '-' | '_'))
        .flat_map(char::to_lowercase)
        .collect()
}

/// The family of a font named `name` in a PDF, as a key: without the subset tag (`ABCDEF+`),
/// what follows the first `-` or `,` (the style: `Arial-BoldMT`, `Arial,Bold`), and the `MT`
/// and `PS` endings of Monotype and PostScript names (`TimesNewRomanPSMT`).
pub fn family_key(name: &str) -> String {
    let bytes = name.as_bytes();
    let name =
        if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(u8::is_ascii_uppercase) {
            &name[7..]
        } else {
            name
        };
    let mut family = name.split(['-', ',']).next().unwrap_or_default();
    for ending in ["PSMT", "MT", "PS"] {
        if family.len() > ending.len()
            && let Some(rest) = family.strip_suffix(ending)
        {
            family = rest;
            break;
        }
    }
    let family = key(family);
    ALIASES
        .iter()
        .find(|(pdf, _)| *pdf == family)
        .map_or(family, |(_, windows)| (*windows).to_owned())
}

/// Whether `text` has Chinese, Japanese or Korean characters, which want a font made for them.
fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c as u32,
            0x2E80..=0x2FDF | 0x3000..=0x30FF | 0x3100..=0x312F | 0x31A0..=0x31FF
            | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF | 0x20000..=0x3134F)
    })
}

/// The installed fonts to try for the words `text` of a line set in `font`, best first, at
/// most [`MAX_TRIED_FONTS`]; each with whether it is of the line's own family.
pub fn candidates(
    font: &EditableLineFont,
    text: &str,
    installed: &[FontInfo],
) -> Vec<(FontId, bool)> {
    let own = family_key(&font.name);
    let fallback: &[&str] = if has_cjk(text) {
        if font.serif {
            CHINESE_SERIF
        } else {
            CHINESE_SANS
        }
    } else if font.monospaced {
        MONOSPACED
    } else if font.serif {
        SERIF
    } else {
        SANS
    };
    let mut scored: Vec<(u32, &FontInfo, bool)> = installed
        .iter()
        .filter_map(|info| {
            let family = key(&info.family);
            let same = !own.is_empty() && family == own;
            let rank = if same {
                1_000
            } else {
                let at = fallback.iter().position(|f| *f == family)?;
                // Earlier in the list is closer.
                500 - 10 * u32::try_from(at).unwrap_or(40)
            };
            let style = 100 * u32::from(info.bold == font.bold)
                + 50 * u32::from(info.italic == font.italic);
            Some((rank + style, info, same))
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.name.to_lowercase().cmp(&b.1.name.to_lowercase()))
    });
    scored
        .into_iter()
        .take(MAX_TRIED_FONTS)
        .map(|(_, info, same)| (info.id, same))
        .collect()
}

/// Whether the installed font `info` is of the family of the line's font `font`: chosen by the
/// user, it is then not a substitute.
pub fn is_own_family(font: &EditableLineFont, info: &FontInfo) -> bool {
    let own = family_key(&font.name);
    !own.is_empty() && key(&info.family) == own
}

/// Whether a refusal of `code` is about the font: another font may set the words.
pub fn is_font_refusal(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::FontUnavailable
            | ErrorCode::FontInvalid
            | ErrorCode::FontNotTrueType
            | ErrorCode::FontVariable
            | ErrorCode::FontColour
            | ErrorCode::FontNotEmbeddable
            | ErrorCode::FontMissingGlyphs
    )
}

/// How long words whose glyphs advance `advance` thousandths of their size come out at `size`
/// points, kept within what a page can be.
pub fn width(advance: f32, size: f32) -> f32 {
    let width = advance * size / 1000.0;
    if width.is_finite() {
        width.clamp(0.0, MAX_PAGE_SIDE_PT)
    } else {
        0.0
    }
}

/// A PDF font name to show: without the subset tag.
pub fn shown_name(name: &str) -> &str {
    let bytes = name.as_bytes();
    if bytes.len() > 7 && bytes[6] == b'+' && bytes[..6].iter().all(u8::is_ascii_uppercase) {
        &name[7..]
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::FontSource;

    use super::*;

    fn line_font(
        name: &str,
        bold: bool,
        italic: bool,
        serif: bool,
        monospaced: bool,
    ) -> EditableLineFont {
        EditableLineFont {
            name: name.to_owned(),
            bold,
            italic,
            serif,
            monospaced,
        }
    }

    fn installed(list: &[(&str, &str, bool, bool)]) -> Vec<FontInfo> {
        list.iter()
            .enumerate()
            .map(|(at, (name, family, bold, italic))| FontInfo {
                id: FontId(at as u32 + 1),
                name: (*name).to_owned(),
                family: (*family).to_owned(),
                bold: *bold,
                italic: *italic,
                source: FontSource::Installed,
            })
            .collect()
    }

    fn windows() -> Vec<FontInfo> {
        installed(&[
            ("Arial", "Arial", false, false),
            ("Arial Bold", "Arial", true, false),
            ("Arial Italic", "Arial", false, true),
            ("Arial Narrow", "Arial Narrow", false, false),
            ("Courier New", "Courier New", false, false),
            ("Times New Roman", "Times New Roman", false, false),
            ("Times New Roman Bold", "Times New Roman", true, false),
            ("Microsoft JhengHei", "Microsoft JhengHei", false, false),
            ("Microsoft JhengHei Bold", "Microsoft JhengHei", true, false),
            ("PMingLiU", "PMingLiU", false, false),
            ("DFKai-SB", "DFKai-SB", false, false),
            ("Segoe UI", "Segoe UI", false, false),
        ])
    }

    fn names(found: &[(FontId, bool)], list: &[FontInfo]) -> Vec<(String, bool)> {
        found
            .iter()
            .map(|(id, same)| {
                let info = list.iter().find(|info| info.id == *id).unwrap();
                (info.name.clone(), *same)
            })
            .collect()
    }

    #[test]
    fn a_pdf_font_name_becomes_the_family_windows_gives() {
        assert_eq!(family_key("ABCDEF+Arial-BoldMT"), "arial");
        assert_eq!(family_key("ArialMT"), "arial");
        assert_eq!(family_key("Arial,Bold"), "arial");
        assert_eq!(family_key("TimesNewRomanPSMT"), "timesnewroman");
        assert_eq!(family_key("TimesNewRomanPS-BoldItalicMT"), "timesnewroman");
        assert_eq!(family_key("Helvetica-Oblique"), "arial");
        assert_eq!(family_key("Times-Roman"), "timesnewroman");
        assert_eq!(family_key("Courier"), "couriernew");
        assert_eq!(family_key("DFKaiShu-SB-Estd-BF"), "dfkaisb");
        assert_eq!(family_key("MicrosoftJhengHei-Bold"), "microsoftjhenghei");
        assert_eq!(family_key("Microsoft JhengHei"), "microsoftjhenghei");
        // Not a subset tag: lowercase, or not six letters.
        assert_eq!(family_key("abcdef+Arial"), "abcdef+arial");
        assert_eq!(family_key("MT"), "mt");
        assert_eq!(family_key(""), "");
    }

    #[test]
    fn the_same_family_comes_first_in_the_line_s_style() {
        let list = windows();
        let found = candidates(
            &line_font("Arial-BoldMT", true, false, false, false),
            "Words",
            &list,
        );
        assert_eq!(
            names(&found, &list),
            [
                ("Arial Bold".to_owned(), true),
                ("Arial".to_owned(), true),
                ("Arial Italic".to_owned(), true),
            ]
        );
        // Arial Narrow is another family: not chosen for Arial.
        assert!(
            !names(&found, &list)
                .iter()
                .any(|(name, _)| name == "Arial Narrow")
        );
    }

    #[test]
    fn a_font_not_installed_falls_back_by_what_it_is_like() {
        let list = windows();
        let serif = candidates(
            &line_font("ABCDEF+Garamond", false, false, true, false),
            "Words",
            &list,
        );
        assert_eq!(
            names(&serif, &list)[0],
            ("Times New Roman".to_owned(), false)
        );
        let mono = candidates(
            &line_font("Inconsolata", false, false, false, true),
            "x = 1",
            &list,
        );
        assert_eq!(names(&mono, &list)[0], ("Courier New".to_owned(), false));
        let sans = candidates(
            &line_font("Futura-Bold", true, false, false, false),
            "Words",
            &list,
        );
        assert_eq!(names(&sans, &list)[0], ("Arial Bold".to_owned(), false));
        let chinese = candidates(
            &line_font("ABCDEF+SimHei", true, false, false, false),
            "你好",
            &list,
        );
        assert_eq!(
            names(&chinese, &list)[0],
            ("Microsoft JhengHei Bold".to_owned(), false)
        );
        let ming = candidates(
            &line_font("ABCDEF+SimSun", false, false, true, false),
            "你好",
            &list,
        );
        assert_eq!(names(&ming, &list)[0], ("PMingLiU".to_owned(), false));
        // The line's own Chinese font, installed, beats the fallback.
        let kai = candidates(
            &line_font("DFKaiShu-SB-Estd-BF", false, false, true, false),
            "你好",
            &list,
        );
        assert_eq!(names(&kai, &list)[0], ("DFKai-SB".to_owned(), true));
    }

    #[test]
    fn at_most_a_few_fonts_are_tried_and_none_when_nothing_is_close() {
        let list = windows();
        assert!(
            candidates(
                &line_font("Arial", false, false, false, false),
                "Words",
                &list
            )
            .len()
                <= MAX_TRIED_FONTS
        );
        let odd = installed(&[("Wingdings", "Wingdings", false, false)]);
        assert!(
            candidates(
                &line_font("Arial", false, false, false, false),
                "Words",
                &odd
            )
            .is_empty()
        );
    }

    #[test]
    fn only_refusals_about_the_font_try_the_next_font() {
        assert!(is_font_refusal(ErrorCode::FontMissingGlyphs));
        assert!(is_font_refusal(ErrorCode::FontNotEmbeddable));
        assert!(!is_font_refusal(ErrorCode::NotAllowed));
        assert!(!is_font_refusal(ErrorCode::InvalidArgument));
    }

    #[test]
    fn the_width_of_the_words_stays_on_a_page() {
        assert!((width(5_000.0, 12.0) - 60.0).abs() < 1e-4);
        assert_eq!(width(-1.0, 12.0), 0.0);
        assert_eq!(width(f32::INFINITY, 12.0), 0.0);
        assert_eq!(width(1e12, 12.0), MAX_PAGE_SIDE_PT);
    }

    #[test]
    fn a_chosen_font_of_the_line_s_family_is_not_a_substitute() {
        let list = windows();
        let font = line_font("ABCDEF+TimesNewRomanPS-BoldMT", true, false, true, false);
        assert!(is_own_family(&font, &list[6]));
        assert!(!is_own_family(&font, &list[0]));
        assert_eq!(
            shown_name("ABCDEF+TimesNewRomanPS-BoldMT"),
            "TimesNewRomanPS-BoldMT"
        );
        assert_eq!(shown_name("Helvetica"), "Helvetica");
    }
}
