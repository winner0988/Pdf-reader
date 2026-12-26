//! What a PDF is made of when it is made of the clipboard (B10-02, #932,
//! docs/architecture/create-pdf.md): the picture on it, or the text when there is no picture.
//!
//! The rules are here, without a clipboard: [`Source`] is what they need of one, which is Windows'
//! (`clipboard.rs`) or a test's. No pixel is decoded and no text is read here: the bytes go to the
//! sandboxed worker as they are. They are in no file, in no message of an error and never on
//! their way to the page.

use std::fmt;

use ipc_contract::limits::MAX_SOURCE_BYTES;
use ipc_contract::types::{CreateKind, ErrorCode, IpcError};

/// The formats of the clipboard that are read. No other is: not a list of files, HTML or RTF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// The registered format "PNG": a PNG file, which programs that know transparency put there.
    Png,
    /// `CF_DIB` and `CF_DIBV5`: a BMP file without its first 14 bytes, with a header that ends
    /// with the pixels' size and format, or a longer one.
    Dib,
    DibV5,
    /// `CF_UNICODETEXT`: UTF-16 that ends with a NUL.
    Text,
}

/// An open clipboard, as [`copied_from`] reads it.
pub trait Source {
    /// Which formats are on it, in the clipboard's order: first those the program put there that
    /// copied, then those Windows makes of them.
    fn formats(&self) -> Vec<Format>;
    /// How many bytes `format` takes; `None` when it cannot be had after all.
    fn size(&self, format: Format) -> Option<usize>;
    /// Adds the first `size` bytes of `format` to `bytes`.
    fn append(&self, format: Format, size: usize, bytes: &mut Vec<u8>) -> Result<(), IpcError>;
}

/// What was on the clipboard, as the worker takes it: the file of a picture, or UTF-16 text with
/// its byte order mark.
pub struct Copied {
    pub kind: CreateKind,
    pub bytes: Vec<u8>,
}

/// What was copied is nobody's business: a log or a failed test says how much it was.
impl fmt::Debug for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Copied")
            .field("kind", &self.kind)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// The picture on the clipboard, or the text when there is no picture. Of the formats of a
/// picture, "PNG" is the one that is a file of its own; else the bitmap the program put there
/// itself, not the one Windows makes of it.
pub fn copied_from(source: &impl Source) -> Result<Copied, IpcError> {
    let formats = source.formats();
    // Asks for the size of no more formats than it needs to: a program may put a format on the
    // clipboard only when it is asked for, and has to make it then.
    let first = |wanted: &[Format]| {
        formats
            .iter()
            .filter(|format| wanted.contains(format))
            .find_map(|format| Some((*format, source.size(*format).filter(|size| *size > 0)?)))
    };
    if let Some((format, size)) = first(&[Format::Png]) {
        return Ok(Copied {
            kind: CreateKind::Image,
            bytes: copy(source, format, size, &[])?,
        });
    }
    if let Some((format, size)) = first(&[Format::Dib, Format::DibV5]) {
        let mut bytes = copy(source, format, size, &[0; FILE_HEADER_BYTES])?;
        let header = bmp_file_header(&bytes[FILE_HEADER_BYTES..]).ok_or_else(|| IpcError {
            code: ErrorCode::Corrupted,
            message: "the bitmap on the clipboard has a header that makes no sense".to_owned(),
        })?;
        bytes[..FILE_HEADER_BYTES].copy_from_slice(&header);
        return Ok(Copied {
            kind: CreateKind::Image,
            bytes,
        });
    }
    if let Some((format, size)) = first(&[Format::Text]) {
        let mut bytes = copy(source, format, size, &UTF16_MARK)?;
        if let Some(end) = end_of_text(&bytes[UTF16_MARK.len()..]) {
            bytes.truncate(UTF16_MARK.len() + end);
            replace_half_pairs(&mut bytes[UTF16_MARK.len()..]);
            return Ok(Copied {
                kind: CreateKind::Text,
                bytes,
            });
        }
    }
    Err(IpcError {
        code: ErrorCode::ClipboardEmpty,
        message: "neither a picture nor a text is on the clipboard".to_owned(),
    })
}

/// The byte order mark of little-endian UTF-16, by which the worker knows the text.
const UTF16_MARK: [u8; 2] = [0xFF, 0xFE];

/// `front`, then the `size` bytes of `format`; refused, before anything is copied, if they are
/// more than the worker takes.
fn copy(
    source: &impl Source,
    format: Format,
    size: usize,
    front: &[u8],
) -> Result<Vec<u8>, IpcError> {
    let too_large = || IpcError {
        code: ErrorCode::TooLarge,
        message: format!("what is on the clipboard is larger than {MAX_SOURCE_BYTES} bytes"),
    };
    let total = size
        .checked_add(front.len())
        .filter(|total| *total <= MAX_SOURCE_BYTES)
        .ok_or_else(too_large)?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(total).map_err(|_| too_large())?;
    bytes.extend_from_slice(front);
    source.append(format, size, &mut bytes)?;
    Ok(bytes)
}

/// Where the text in `utf16` ends, in bytes: at its NUL, or where the bytes do. `None` when
/// there is nothing to read in it.
fn end_of_text(utf16: &[u8]) -> Option<usize> {
    let units = utf16.as_chunks::<2>().0;
    let end = units
        .iter()
        .position(|unit| *unit == [0, 0])
        .unwrap_or(units.len());
    // Every space there is takes one unit; half of a pair is no space.
    let words = units[..end].iter().any(|unit| {
        !char::from_u32(u32::from(u16::from_le_bytes(*unit))).is_some_and(char::is_whitespace)
    });
    words.then_some(end * 2)
}

/// Puts U+FFFD where `utf16` has half of a surrogate pair, as Windows does when it turns text into
/// UTF-8: the worker takes no text with one, and the rest of what was copied is all right.
fn replace_half_pairs(utf16: &mut [u8]) {
    let units = utf16.as_chunks_mut::<2>().0;
    let mut at = 0;
    while at < units.len() {
        let unit = u16::from_le_bytes(units[at]);
        let next = units.get(at + 1).map(|unit| u16::from_le_bytes(*unit));
        match (unit, next) {
            (0xD800..=0xDBFF, Some(0xDC00..=0xDFFF)) => at += 1,
            (0xD800..=0xDFFF, _) => units[at] = 0xFFFD_u16.to_le_bytes(),
            _ => {}
        }
        at += 1;
    }
}

/// The length of a BMP file's first header, which a bitmap on the clipboard comes without.
const FILE_HEADER_BYTES: usize = 14;

/// The first header of the BMP file that `dib`, a bitmap as the clipboard has it, is the rest of.
/// Of the bitmap, only the fields are read that say where the pixels start. `None` if they make
/// no sense: whether the pixels are all there, and what they are, the worker finds out.
fn bmp_file_header(dib: &[u8]) -> Option<[u8; FILE_HEADER_BYTES]> {
    /// `biCompression`: none, the two run lengths, and the masks of the colours of a pixel (three
    /// of them, or four with the alpha). The others are a printer's.
    const RGB: u32 = 0;
    const RLE8: u32 = 1;
    const RLE4: u32 = 2;
    const BITFIELDS: u32 = 3;
    const ALPHA_BITFIELDS: u32 = 6;
    /// `BITMAPINFOHEADER`, after which the masks come; the longer headers have them in it.
    const SHORT_HEADER: usize = 40;
    const MASKS_BYTES: usize = 12;

    let u32_at = |at: usize| {
        dib.get(at..)
            .and_then(|rest| rest.first_chunk::<4>())
            .map(|bytes| u32::from_le_bytes(*bytes))
    };
    let header = usize::try_from(u32_at(0)?).ok()?;
    if !matches!(header, SHORT_HEADER | 52 | 56 | 108 | 124) || dib.len() < header {
        return None;
    }
    let (width, height) = (u32_at(4)?.cast_signed(), u32_at(8)?.cast_signed());
    // The number of planes comes before the bits of a pixel; a height below zero has the top row
    // first.
    let bits = u32_at(12)? >> 16;
    if width <= 0 || height == 0 || height == i32::MIN {
        return None;
    }
    let after_header = match (u32_at(16)?, bits) {
        (RGB, 1 | 4 | 8 | 16 | 24 | 32) | (RLE8, 8) | (RLE4, 4) => 0,
        (BITFIELDS, 16 | 32) if header == SHORT_HEADER => MASKS_BYTES,
        (ALPHA_BITFIELDS, 16 | 32) if header == SHORT_HEADER => MASKS_BYTES + 4,
        (BITFIELDS, 16 | 32) => {
            // Some programs have the masks after a longer header too, where they are in it
            // already: the same ones again, with room for every pixel after them.
            let again = header..header + MASKS_BYTES;
            let row = (u64::from(width.unsigned_abs()) * u64::from(bits)).div_ceil(32) * 4;
            let room = dib.len().saturating_sub(again.end) as u64;
            let repeated = dib.get(again) == dib.get(SHORT_HEADER..SHORT_HEADER + MASKS_BYTES)
                && u64::from(height.unsigned_abs())
                    .checked_mul(row)
                    .is_some_and(|pixels| pixels <= room);
            if repeated { MASKS_BYTES } else { 0 }
        }
        _ => return None,
    };
    // The colours of a picture with a palette, all of them when the header does not say how many;
    // one without may have some all the same, for a screen that has few.
    let most_colours: u32 = if bits <= 8 { 1 << bits } else { 256 };
    let colours = match u32_at(32)? {
        0 if bits <= 8 => most_colours,
        colours if colours <= most_colours => colours,
        _ => return None,
    };
    let pixels = header + after_header + usize::try_from(colours).ok()? * 4;
    if pixels >= dib.len() {
        return None;
    }
    let mut file = [0; FILE_HEADER_BYTES];
    file[..2].copy_from_slice(b"BM");
    let size = u32::try_from(FILE_HEADER_BYTES.checked_add(dib.len())?).ok()?;
    file[2..6].copy_from_slice(&size.to_le_bytes());
    let start = u32::try_from(FILE_HEADER_BYTES + pixels).ok()?;
    file[10..].copy_from_slice(&start.to_le_bytes());
    Some(file)
}

#[cfg(test)]
pub mod tests {
    use std::cell::RefCell;

    use super::*;

    /// A clipboard that is not the computer's: some formats, and which of them were copied.
    #[derive(Default)]
    pub struct Fake {
        formats: Vec<(Format, Vec<u8>)>,
        copied: RefCell<Vec<Format>>,
        /// Whose size was asked for, which a program may have to make the format for.
        asked: RefCell<Vec<Format>>,
    }

    impl Fake {
        pub fn with(formats: &[(Format, &[u8])]) -> Self {
            Self {
                formats: formats
                    .iter()
                    .map(|(format, bytes)| (*format, bytes.to_vec()))
                    .collect(),
                copied: RefCell::default(),
                asked: RefCell::default(),
            }
        }

        fn bytes(&self, format: Format) -> &[u8] {
            &self
                .formats
                .iter()
                .find(|(other, _)| *other == format)
                .expect("a format that is there")
                .1
        }
    }

    impl Source for Fake {
        fn formats(&self) -> Vec<Format> {
            self.formats.iter().map(|(format, _)| *format).collect()
        }
        fn size(&self, format: Format) -> Option<usize> {
            self.asked.borrow_mut().push(format);
            Some(self.bytes(format).len())
        }
        fn append(&self, format: Format, size: usize, bytes: &mut Vec<u8>) -> Result<(), IpcError> {
            self.copied.borrow_mut().push(format);
            bytes.extend_from_slice(&self.bytes(format)[..size]);
            Ok(())
        }
    }

    pub fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    /// A bitmap as the clipboard has it, with a header of `header` bytes: `width` by `height`
    /// pixels of `bits` bits, with what comes `between` the header and the pixels.
    pub fn dib(
        header: u32,
        (width, height): (i32, i32),
        bits: u16,
        compression: u32,
        colours: u32,
        between: &[u8],
    ) -> Vec<u8> {
        let mut bytes = header.to_le_bytes().to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&bits.to_le_bytes());
        bytes.extend_from_slice(&compression.to_le_bytes());
        bytes.extend_from_slice(&[0; 12]);
        bytes.extend_from_slice(&colours.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.resize(header as usize, 0);
        if header > 40 && compression == 3 {
            bytes[40..52].copy_from_slice(&MASKS);
        }
        bytes.extend_from_slice(between);
        let row = (width.unsigned_abs() * u32::from(bits)).div_ceil(32) * 4;
        let pixels = (row * height.unsigned_abs()) as usize;
        bytes.resize(bytes.len() + pixels, 0x7F);
        bytes
    }

    /// Red, green and blue in a pixel of 32 bits, as the masks of a bitmap say it.
    const MASKS: [u8; 12] = [0, 0, 0xFF, 0, 0, 0xFF, 0, 0, 0xFF, 0, 0, 0];

    /// Where the pixels start in the BMP file made of `dib`.
    fn pixels_at(dib: &[u8]) -> Option<usize> {
        let file = bmp_file_header(dib)?;
        assert_eq!(&file[..2], b"BM");
        assert_eq!(file[2..6], ((14 + dib.len()) as u32).to_le_bytes());
        assert_eq!(file[6..10], [0; 4]);
        Some(u32::from_le_bytes(file[10..14].try_into().unwrap()) as usize)
    }

    fn refused(source: &Fake) -> ErrorCode {
        let error = copied_from(source).expect_err("refused");
        for private in ["secret", "7F", "127"] {
            assert!(!error.message.contains(private), "{}", error.message);
        }
        error.code
    }

    #[test]
    fn a_picture_wins_over_a_text_and_a_png_over_a_bitmap() {
        let words = utf16("secret\0");
        let bitmap = dib(40, (2, 2), 24, 0, 0, &[]);
        let png = b"\x89PNG and the rest of the file";
        let everything = Fake::with(&[
            (Format::Text, &words),
            (Format::DibV5, &dib(124, (2, 2), 32, 3, 0, &[])),
            (Format::Dib, &bitmap),
            (Format::Png, png),
        ]);
        let copied = copied_from(&everything).unwrap();
        assert_eq!(
            (copied.kind, &copied.bytes[..]),
            (CreateKind::Image, &png[..])
        );
        // Only what is used leaves the clipboard, and no other format has to be made for it.
        assert_eq!(*everything.copied.borrow(), [Format::Png]);
        assert_eq!(*everything.asked.borrow(), [Format::Png]);

        let copied = copied_from(&Fake::with(&[
            (Format::Text, &words),
            (Format::Dib, &bitmap),
        ]))
        .unwrap();
        assert_eq!(copied.kind, CreateKind::Image);
        assert_eq!(copied.bytes[14..], bitmap);
        assert_eq!(copied.bytes[..14], bmp_file_header(&bitmap).unwrap());
    }

    #[test]
    fn of_two_bitmaps_the_one_the_program_put_there_is_read() {
        let (short, long) = (
            dib(40, (2, 2), 24, 0, 0, &[]),
            dib(124, (2, 2), 32, 3, 0, &[]),
        );
        let first_dib = Fake::with(&[(Format::Dib, &short), (Format::DibV5, &long)]);
        assert_eq!(copied_from(&first_dib).unwrap().bytes[14..], short);
        let first_v5 = Fake::with(&[(Format::DibV5, &long), (Format::Dib, &short)]);
        assert_eq!(copied_from(&first_v5).unwrap().bytes[14..], long);
    }

    #[test]
    fn a_text_is_taken_up_to_its_nul_with_the_mark_the_worker_knows_it_by() {
        let copied = |text: &str| copied_from(&Fake::with(&[(Format::Text, &utf16(text))]));
        let words = copied("機密 one\r\ntwo\0left over from before").unwrap();
        assert_eq!(words.kind, CreateKind::Text);
        assert_eq!(words.bytes[..2], [0xFF, 0xFE]);
        assert_eq!(words.bytes[2..], utf16("機密 one\r\ntwo"));
        // Without a NUL it ends where the bytes do, and half a unit is left out.
        let mut odd = utf16("ab");
        odd.push(b'c');
        let words = copied_from(&Fake::with(&[(Format::Text, &odd)])).unwrap();
        assert_eq!(words.bytes[2..], utf16("ab"));
        // Characters outside the first plane are no spaces.
        assert!(copied("😀\0").is_ok());
        // Nothing but spaces, or a NUL at once: no text.
        for nothing in ["\0", " \t\r\n\u{3000}\0", "\0words after the end", ""] {
            assert_eq!(
                copied(nothing).expect_err("nothing").code,
                ErrorCode::ClipboardEmpty,
                "{nothing:?}"
            );
        }
        // How much, never what: this is what a log or a failed test would have.
        assert_eq!(
            format!("{:?}", copied("secret\0").unwrap()),
            "Copied { kind: Text, bytes: 14 }"
        );
    }

    #[test]
    fn half_of_a_surrogate_pair_does_not_cost_the_rest_of_the_text() {
        let text = |units: &[u16]| {
            let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
            let copied = copied_from(&Fake::with(&[(Format::Text, &bytes)])).unwrap();
            let units = copied.bytes[2..].as_chunks::<2>().0;
            // As the worker reads it: strictly.
            String::from_utf16(
                &units
                    .iter()
                    .map(|b| u16::from_le_bytes(*b))
                    .collect::<Vec<_>>(),
            )
            .expect("text the worker takes")
        };
        let (high, low) = (0xD83D, 0xDE00);
        for (units, expected) in [
            (vec![0x61, high, low, 0x62], "a😀b"),
            (vec![0x61, high, 0x62], "a\u{FFFD}b"),
            (vec![0x61, low, 0x62], "a\u{FFFD}b"),
            (vec![high, high, low], "\u{FFFD}😀"),
            (vec![low, high], "\u{FFFD}\u{FFFD}"),
            // The pair is cut by the end of the text.
            (vec![0x61, high, 0, low], "a\u{FFFD}"),
        ] {
            assert_eq!(text(&units), expected, "{units:04X?}");
        }
    }

    #[test]
    fn neither_a_picture_nor_a_text_is_nothing_to_make_a_pdf_of() {
        assert_eq!(refused(&Fake::default()), ErrorCode::ClipboardEmpty);
        // A format that is there in name only is as if it were not there.
        assert_eq!(
            refused(&Fake::with(&[(Format::Png, b""), (Format::Text, b"")])),
            ErrorCode::ClipboardEmpty
        );
        let words = utf16("words\0");
        let copied = copied_from(&Fake::with(&[(Format::Png, b""), (Format::Text, &words)]));
        assert_eq!(copied.unwrap().kind, CreateKind::Text);
    }

    #[test]
    fn what_is_too_large_is_refused_before_it_is_copied() {
        let large = vec![0x7F; MAX_SOURCE_BYTES + 1];
        for (format, most) in [
            (Format::Png, MAX_SOURCE_BYTES),
            (Format::Dib, MAX_SOURCE_BYTES - 14),
            (Format::DibV5, MAX_SOURCE_BYTES - 14),
            (Format::Text, MAX_SOURCE_BYTES - 2),
        ] {
            let more = Fake::with(&[(format, &large[..=most])]);
            assert_eq!(refused(&more), ErrorCode::TooLarge, "{format:?}");
            assert!(more.copied.borrow().is_empty(), "{format:?} was copied");
        }
        // The most there may be is taken, and then no more than that goes to the worker.
        let most = Fake::with(&[(Format::Text, &large[..MAX_SOURCE_BYTES - 2])]);
        assert_eq!(copied_from(&most).unwrap().bytes.len(), MAX_SOURCE_BYTES);
        // A picture that is too large is not made up for by the text next to it.
        let words = utf16("words\0");
        let both = Fake::with(&[(Format::Png, &large), (Format::Text, &words)]);
        assert_eq!(refused(&both), ErrorCode::TooLarge);
    }

    #[test]
    fn a_bitmap_is_given_the_file_header_that_says_where_its_pixels_start() {
        let palette = |colours: usize| vec![0; colours * 4];
        for (what, bitmap, pixels) in [
            ("24 bits", dib(40, (3, 2), 24, 0, 0, &[]), 40),
            ("the top row first", dib(40, (3, -2), 32, 0, 0, &[]), 40),
            ("16 bits", dib(40, (3, 2), 16, 0, 0, &[]), 40),
            ("masks", dib(40, (3, 2), 32, 3, 0, &MASKS), 52),
            ("four masks", dib(40, (3, 2), 32, 6, 0, &[0; 16]), 56),
            (
                "a palette",
                dib(40, (3, 2), 8, 0, 0, &palette(256)),
                40 + 1024,
            ),
            (
                "some colours",
                dib(40, (3, 2), 8, 0, 7, &palette(7)),
                40 + 28,
            ),
            (
                "16 colours",
                dib(40, (3, 2), 4, 0, 0, &palette(16)),
                40 + 64,
            ),
            ("two colours", dib(40, (3, 2), 1, 0, 0, &palette(2)), 40 + 8),
            ("run lengths", dib(40, (3, 2), 8, 1, 2, &palette(2)), 40 + 8),
            (
                "needless colours",
                dib(40, (3, 2), 24, 0, 5, &palette(5)),
                40 + 20,
            ),
            ("masks in the header", dib(52, (3, 2), 32, 3, 0, &[]), 52),
            ("a V4 header", dib(108, (3, 2), 32, 3, 0, &[]), 108),
            ("a V5 header", dib(124, (3, 2), 32, 3, 0, &[]), 124),
            ("a V5 header, 24 bits", dib(124, (3, 2), 24, 0, 0, &[]), 124),
            ("the masks again", dib(124, (3, 2), 32, 3, 0, &MASKS), 136),
        ] {
            assert_eq!(pixels_at(&bitmap), Some(14 + pixels), "{what}");
        }
        // Pixels that look like the masks are pixels when there would be too few without them.
        let mut lookalike = dib(124, (3, 2), 32, 3, 0, &[]);
        lookalike[124..136].copy_from_slice(&MASKS);
        assert_eq!(pixels_at(&lookalike), Some(14 + 124));
    }

    #[test]
    fn a_bitmap_whose_header_makes_no_sense_is_refused() {
        let good = dib(40, (3, 2), 24, 0, 0, &[]);
        assert!(bmp_file_header(&good).is_some(), "the control");
        let changed = |at: usize, bytes: &[u8]| {
            let mut bad = good.clone();
            bad[at..at + bytes.len()].copy_from_slice(bytes);
            bad
        };
        let mut bad = vec![
            ("the header of OS/2", changed(0, &12u32.to_le_bytes())),
            ("no header", changed(0, &[0; 4])),
            ("a header larger than anything", changed(0, &[0xFF; 4])),
            (
                "a header larger than the bitmap",
                changed(0, &124u32.to_le_bytes()),
            ),
            ("no width", changed(4, &[0; 4])),
            ("a width below zero", changed(4, &(-3i32).to_le_bytes())),
            ("no height", changed(8, &[0; 4])),
            (
                "a height without an opposite",
                changed(8, &i32::MIN.to_le_bytes()),
            ),
            ("no bits", changed(14, &[0; 2])),
            ("7 bits", changed(14, &7u16.to_le_bytes())),
            ("64 bits", changed(14, &64u16.to_le_bytes())),
            ("a JPEG for a printer", changed(16, &4u32.to_le_bytes())),
            ("a PNG for a printer", changed(16, &5u32.to_le_bytes())),
            ("masks of 24 bits", changed(16, &3u32.to_le_bytes())),
            ("run lengths of 24 bits", changed(16, &1u32.to_le_bytes())),
            ("more colours than anything", changed(32, &[0xFF; 4])),
            (
                "more colours than there is room for",
                changed(32, &200u32.to_le_bytes()),
            ),
            (
                "more colours than 8 bits tell apart",
                dib(40, (3, 2), 8, 0, 257, &[0; 257 * 4]),
            ),
            (
                "four masks after a longer header",
                dib(124, (3, 2), 32, 6, 0, &[0; 16]),
            ),
            ("no pixels", good[..40].to_vec()),
            (
                "a palette and no pixels",
                dib(40, (3, 2), 8, 0, 0, &[0; 256 * 4])[..40 + 256 * 4].to_vec(),
            ),
        ];
        // Cut anywhere before its pixels.
        for end in 0..40 {
            bad.push(("cut short", good[..end].to_vec()));
        }
        for (what, bitmap) in bad {
            assert_eq!(bmp_file_header(&bitmap), None, "{what}");
            if !bitmap.is_empty() {
                let clipboard = Fake::with(&[(Format::Dib, &bitmap)]);
                assert_eq!(refused(&clipboard), ErrorCode::Corrupted, "{what}");
            }
        }
        // The largest numbers a header can have are no trouble.
        for (width, height) in [(i32::MAX, i32::MAX), (i32::MAX, i32::MIN + 1)] {
            let mut huge = dib(124, (3, 2), 32, 3, 0, &MASKS);
            huge[4..8].copy_from_slice(&width.to_le_bytes());
            huge[8..12].copy_from_slice(&height.to_le_bytes());
            assert_eq!(pixels_at(&huge), Some(14 + 124));
        }
    }
}
