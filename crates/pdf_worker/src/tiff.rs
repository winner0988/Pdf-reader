//! A TIFF file of one picture, for exporting a page (#930, docs/architecture/export.md): baseline
//! TIFF 6.0, little-endian, 8-bit RGB in strips, each row packed with PackBits (lossless).
//!
//! The file has only the twelve tags a baseline RGB picture must have. It does not say which
//! program made it, when, for whom or from what file: those tags exist, and are not written.
//!
//! The pixels are the worker's own (a page MuPDF has drawn); nothing here reads a TIFF file.

/// The first bytes: little-endian, then the number 42.
const MAGIC: [u8; 4] = [b'I', b'I', 42, 0];
/// About how much of the picture, unpacked, goes into one strip: what TIFF 6.0 advises.
const STRIP_BYTES: usize = 8 * 1024;
/// The longest run, copied or repeated, that one PackBits packet holds.
const MAX_RUN: usize = 128;
/// Bytes of a pixel: red, green and blue.
const RGB: usize = 3;
/// Resolutions are written in thousandths of a dot per inch.
const RESOLUTION_UNITS: u32 = 1000;

/// The types a tag's value has here.
const SHORT: u16 = 3;
const LONG: u16 = 4;
const RATIONAL: u16 = 5;

/// Why there is no file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The file would be larger than its limit.
    TooLarge,
    /// The samples are not a picture of the size given, or the resolution is not one.
    Invalid,
}

/// A picture to write: `height` rows of `width` RGB pixels, each row `stride` bytes after the one
/// before it (what is between a row's end and the next row is not looked at).
pub struct Picture<'a> {
    pub samples: &'a [u8],
    pub stride: usize,
    pub width: u32,
    pub height: u32,
    /// Pixels per inch, both ways.
    pub dots_per_inch: f64,
}

/// Appends the packed rows of a checked `picture` to `out`, in strips of `rows_per_strip`, and
/// stops at the first row that takes `out` past `limit`. Returns where each strip starts and how
/// long it is.
fn pack_strips(
    picture: &Picture,
    row_bytes: usize,
    rows_per_strip: usize,
    limit: usize,
    out: &mut Vec<u8>,
) -> Result<(Vec<u32>, Vec<u32>), Error> {
    let height = to_usize(picture.height)?;
    let strips = height.div_ceil(rows_per_strip);
    let (mut offsets, mut counts) = (Vec::with_capacity(strips), Vec::with_capacity(strips));
    for strip in 0..strips {
        let start = out.len();
        let first = strip * rows_per_strip;
        for row in first..height.min(first + rows_per_strip) {
            let at = row * picture.stride;
            pack_bits(&picture.samples[at..at + row_bytes], out);
            if out.len() > limit {
                return Err(Error::TooLarge);
            }
        }
        offsets.push(to_u32(start)?);
        counts.push(to_u32(out.len() - start)?);
    }
    Ok((offsets, counts))
}

/// The TIFF file of `picture`, of at most `limit` bytes. The size is checked after every row, so
/// what is written while it is made is never more than the limit, one packed row and the tables
/// (eight bytes a strip); the vector it is in may reserve up to twice that, as vectors do.
pub fn encode(picture: &Picture, limit: usize) -> Result<Vec<u8>, Error> {
    let (width, height) = (to_usize(picture.width)?, to_usize(picture.height)?);
    let row_bytes = width.checked_mul(RGB).ok_or(Error::Invalid)?;
    if width == 0 || height == 0 || picture.stride < row_bytes {
        return Err(Error::Invalid);
    }
    // The last row need not be followed by the space there is between two rows.
    let needed = picture
        .stride
        .checked_mul(height - 1)
        .and_then(|before| before.checked_add(row_bytes))
        .ok_or(Error::Invalid)?;
    if picture.samples.len() < needed {
        return Err(Error::Invalid);
    }
    let (numerator, denominator) = resolution(picture.dots_per_inch)?;

    // The header, whose offset of the directory is filled in at the end; then the strips.
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&[0; 4]);
    let rows_per_strip = (STRIP_BYTES / row_bytes).clamp(1, height);
    let strips = height.div_ceil(rows_per_strip);
    let (offsets, counts) = pack_strips(picture, row_bytes, rows_per_strip, limit, &mut out)?;

    // What does not fit in a tag, each on an even offset, as the format asks.
    let bits = value(&mut out, &[8, 0, 8, 0, 8, 0])?;
    let mut rational = numerator.to_le_bytes().to_vec();
    rational.extend_from_slice(&denominator.to_le_bytes());
    let across = value(&mut out, &rational)?;
    let down = value(&mut out, &rational)?;
    let count = to_u32(strips)?;
    // A single number is in the tag itself.
    let (offsets, counts) = if let ([offset], [bytes]) = (&offsets[..], &counts[..]) {
        (*offset, *bytes)
    } else {
        (longs(&mut out, &offsets)?, longs(&mut out, &counts)?)
    };

    // The directory: the tags in the order of their numbers, and no other directory after it.
    let tags: [(u16, u16, u32, u32); 12] = [
        (256, LONG, 1, picture.width),
        (257, LONG, 1, picture.height),
        // BitsPerSample: 8, 8, 8.
        (258, SHORT, 3, bits),
        // Compression: PackBits.
        (259, SHORT, 1, 32773),
        // PhotometricInterpretation: RGB.
        (262, SHORT, 1, 2),
        // StripOffsets.
        (273, LONG, count, offsets),
        // SamplesPerPixel.
        (277, SHORT, 1, 3),
        (278, LONG, 1, to_u32(rows_per_strip)?),
        // StripByteCounts.
        (279, LONG, count, counts),
        // XResolution and YResolution, in the unit after them: the inch.
        (282, RATIONAL, 1, across),
        (283, RATIONAL, 1, down),
        (296, SHORT, 1, 2),
    ];
    let mut directory = (tags.len() as u16).to_le_bytes().to_vec();
    for (tag, kind, count, value) in tags {
        directory.extend_from_slice(&tag.to_le_bytes());
        directory.extend_from_slice(&kind.to_le_bytes());
        directory.extend_from_slice(&count.to_le_bytes());
        // A SHORT is in the first two bytes: the same as a LONG, when little-endian.
        directory.extend_from_slice(&value.to_le_bytes());
    }
    directory.extend_from_slice(&[0; 4]);
    let directory = value(&mut out, &directory)?;
    out[4..8].copy_from_slice(&directory.to_le_bytes());
    if out.len() > limit {
        return Err(Error::TooLarge);
    }
    Ok(out)
}

fn to_usize(value: u32) -> Result<usize, Error> {
    usize::try_from(value).map_err(|_| Error::Invalid)
}

/// An offset or a length as the format has them, in 32 bits.
fn to_u32(value: usize) -> Result<u32, Error> {
    u32::try_from(value).map_err(|_| Error::TooLarge)
}

/// Puts `bytes` on the next even offset of `out`, and returns that offset.
fn value(out: &mut Vec<u8>, bytes: &[u8]) -> Result<u32, Error> {
    if out.len() % 2 == 1 {
        out.push(0);
    }
    let at = to_u32(out.len())?;
    out.extend_from_slice(bytes);
    Ok(at)
}

fn longs(out: &mut Vec<u8>, numbers: &[u32]) -> Result<u32, Error> {
    let bytes: Vec<u8> = numbers.iter().flat_map(|n| n.to_le_bytes()).collect();
    value(out, &bytes)
}

/// `dots_per_inch` as a fraction in its lowest terms, to a thousandth: 150 is 150/1.
fn resolution(dots_per_inch: f64) -> Result<(u32, u32), Error> {
    let units = (dots_per_inch * f64::from(RESOLUTION_UNITS)).round();
    // Not a number fails this too.
    if !(1.0..=f64::from(u32::MAX)).contains(&units) {
        return Err(Error::Invalid);
    }
    let units = units as u32;
    let (mut divisor, mut rest) = (units, RESOLUTION_UNITS);
    while rest != 0 {
        (divisor, rest) = (rest, divisor % rest);
    }
    Ok((units / divisor, RESOLUTION_UNITS / divisor))
}

/// Packs one row onto the end of `out` with PackBits: packets of a byte repeated up to 128 times
/// (two bytes: how often, the byte) or of up to 128 bytes as they are (one byte more: how many).
///
/// Only three equal bytes or more are made a run: each saves at least the byte that the packet
/// after it costs, so a row never grows by more than one byte for every 128 it has.
fn pack_bits(row: &[u8], out: &mut Vec<u8>) {
    let mut at = 0;
    // Where the bytes that are to be copied as they are start.
    let mut literal = 0;
    while at < row.len() {
        let byte = row[at];
        let run = row[at..]
            .iter()
            .take(MAX_RUN)
            .take_while(|&&next| next == byte)
            .count();
        if run >= 3 {
            copy(&row[literal..at], out);
            // -(run - 1) as a signed byte: -2 to -127, never -128, which means nothing.
            out.push((257 - run) as u8);
            out.push(byte);
            at += run;
            literal = at;
        } else {
            at += run;
        }
    }
    copy(&row[literal..], out);
}

/// `bytes` as they are, in packets of at most 128.
fn copy(bytes: &[u8], out: &mut Vec<u8>) {
    for packet in bytes.chunks(MAX_RUN) {
        out.push((packet.len() - 1) as u8);
        out.extend_from_slice(packet);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use ipc_contract::limits::{MAX_RASTER_PIXELS, MAX_RASTER_SIDE_PX, MAX_TIFF_BYTES};
    use mupdf::Image;

    use super::*;

    /// A TIFF file read back by these tests, written from the specification and sharing nothing
    /// with the writer above. It is strict: whatever is not as TIFF 6.0 says panics.
    #[derive(Debug)]
    pub(crate) struct Decoded {
        pub width: u32,
        pub height: u32,
        /// Every tag there is: its number, type, and values.
        pub tags: Vec<(u16, u16, Vec<u32>)>,
        /// RGB without padding.
        pub rgb: Vec<u8>,
    }

    impl Decoded {
        pub fn tag(&self, number: u16) -> &[u32] {
            let found = self.tags.iter().find(|tag| tag.0 == number);
            &found.unwrap_or_else(|| panic!("no tag {number}")).2
        }
    }

    pub(crate) fn decode(file: &[u8]) -> Decoded {
        let short = |at: usize| u32::from(file[at]) | (u32::from(file[at + 1]) << 8);
        let long = |at: usize| short(at) | (short(at + 2) << 16);
        assert_eq!(&file[..2], b"II");
        assert_eq!(short(2), 42);
        let directory = long(4) as usize;
        assert_eq!(directory % 2, 0, "the directory is on an even offset");
        let mut tags = Vec::new();
        for entry in 0..short(directory) as usize {
            let at = directory + 2 + entry * 12;
            let (kind, count) = (short(at + 2) as u16, long(at + 4) as usize);
            // A rational is read as the two numbers it is made of.
            let (size, numbers) = match kind {
                3 => (2, count),
                4 => (4, count),
                5 => (4, count * 2),
                other => panic!("type {other}"),
            };
            let values = if size * numbers <= 4 {
                at + 8
            } else {
                let offset = long(at + 8) as usize;
                assert_eq!(offset % 2, 0, "values are on even offsets");
                offset
            };
            let values = (0..numbers)
                .map(|n| match size {
                    2 => short(values + n * 2),
                    _ => long(values + n * 4),
                })
                .collect();
            tags.push((short(at) as u16, kind, values));
        }
        let end = directory + 2 + tags.len() * 12;
        assert_eq!(long(end), 0, "one directory only");
        assert_eq!(file.len(), end + 4, "nothing after the directory");
        assert!(
            tags.windows(2).all(|pair| pair[0].0 < pair[1].0),
            "tags are in order"
        );

        let mut decoded = Decoded {
            width: 0,
            height: 0,
            tags,
            rgb: Vec::new(),
        };
        let one = |number| match decoded.tag(number) {
            [value] => *value,
            more => panic!("tag {number}: {more:?}"),
        };
        let (width, height, rows_per_strip) = (one(256), one(257), one(278));
        assert_eq!(decoded.tag(258), [8, 8, 8]);
        assert_eq!((one(259), one(262), one(277)), (32773, 2, 3));
        let row = width as usize * 3;
        let (offsets, counts) = (decoded.tag(273), decoded.tag(279));
        assert_eq!(offsets.len(), height.div_ceil(rows_per_strip) as usize);
        assert_eq!(offsets.len(), counts.len());
        let mut rgb = Vec::new();
        for (strip, (&offset, &count)) in offsets.iter().zip(counts).enumerate() {
            let rows = rows_per_strip.min(height - strip as u32 * rows_per_strip) as usize;
            let mut packed = &file[offset as usize..][..count as usize];
            for _ in 0..rows {
                // No packet goes over the end of a row.
                let row_end = rgb.len() + row;
                while rgb.len() < row_end {
                    let (&head, rest) = packed.split_first().expect("a packet");
                    if head < 128 {
                        let (bytes, rest) = rest.split_at(usize::from(head) + 1);
                        rgb.extend_from_slice(bytes);
                        packed = rest;
                    } else {
                        assert_ne!(head, 128, "a packet that says nothing");
                        rgb.resize(rgb.len() + 257 - usize::from(head), rest[0]);
                        packed = &rest[1..];
                    }
                }
                assert_eq!(rgb.len(), row_end);
            }
            assert!(packed.is_empty(), "nothing after a strip's last row");
        }
        assert_eq!(rgb.len(), row * height as usize);
        decoded.width = width;
        decoded.height = height;
        decoded.rgb = rgb;
        decoded
    }

    /// The pixels MuPDF reads in a picture file: a second decoder, independent of this one.
    pub(crate) fn mupdf_rgb(file: &[u8]) -> (u32, u32, Vec<u8>) {
        let pixmap = Image::from_bytes(file)
            .and_then(|image| image.to_pixmap())
            .expect("a picture MuPDF can open");
        assert_eq!(pixmap.n(), 3, "RGB without alpha");
        let stride = usize::try_from(pixmap.stride()).unwrap();
        let row = pixmap.width() as usize * 3;
        let rgb = pixmap
            .samples()
            .chunks_exact(stride)
            .flat_map(|line| line[..row].to_vec())
            .collect();
        (pixmap.width(), pixmap.height(), rgb)
    }

    /// Bytes that look random and are the same every time.
    fn noise(count: usize, mut seed: u32) -> Vec<u8> {
        (0..count)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                (seed >> 11) as u8
            })
            .collect()
    }

    fn picture(samples: &[u8], width: u32, height: u32) -> Picture<'_> {
        Picture {
            samples,
            stride: width as usize * 3,
            width,
            height,
            dots_per_inch: 150.0,
        }
    }

    fn unpack(mut packed: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some((&head, rest)) = packed.split_first() {
            assert_ne!(head, 128);
            if head < 128 {
                let (bytes, rest) = rest.split_at(usize::from(head) + 1);
                out.extend_from_slice(bytes);
                packed = rest;
            } else {
                out.resize(out.len() + 257 - usize::from(head), rest[0]);
                packed = &rest[1..];
            }
        }
        out
    }

    fn pack(row: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        pack_bits(row, &mut out);
        out
    }

    #[test]
    fn pack_bits_packs_the_example_of_the_specification() {
        // TIFF 6.0, section 9 (Apple's own example): 24 bytes become 15.
        let row = [
            0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0xAA, 0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A, 0x22,
            0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA,
        ];
        let packed = [
            0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A, 0xFD, 0xAA, 0x03, 0x80, 0x00, 0x2A, 0x22, 0xF7,
            0xAA,
        ];
        assert_eq!(pack(&row), packed);
        assert_eq!(unpack(&packed), row);
    }

    #[test]
    fn pack_bits_splits_runs_and_copies_at_their_limits() {
        assert!(pack(&[]).is_empty());
        assert_eq!(pack(&[7]), [0, 7]);
        // Two equal bytes are not worth a run; three are.
        assert_eq!(pack(&[7, 7]), [1, 7, 7]);
        assert_eq!(pack(&[7, 7, 7]), [0xFE, 7]);
        // A run of 128 is the longest, as -127; one byte more starts another packet.
        assert_eq!(pack(&[7; 127]), [0x82, 7]);
        assert_eq!(pack(&[7; 128]), [0x81, 7]);
        assert_eq!(pack(&[7; 129]), [0x81, 7, 0, 7]);
        assert_eq!(pack(&[7; 131]), [0x81, 7, 0xFE, 7]);
        assert_eq!(pack(&[7; 256]), [0x81, 7, 0x81, 7]);
        // So is a copy of 128.
        let different: Vec<u8> = (0..=255).collect();
        for (count, packets) in [(127, 1), (128, 1), (129, 2), (256, 2)] {
            let packed = pack(&different[..count]);
            assert_eq!(usize::from(packed[0]), count.min(128) - 1);
            assert_eq!(packed.len(), count + packets, "{count}");
            assert_eq!(unpack(&packed), different[..count]);
        }
        // A copy, a run, and a copy.
        assert_eq!(pack(&[1, 2, 9, 9, 9, 3]), [1, 1, 2, 0xFE, 9, 0, 3]);
    }

    #[test]
    fn pack_bits_never_grows_a_row_by_more_than_one_byte_in_128() {
        let mut seed = 1;
        for length in (0..600).chain([8192 * 3]) {
            // From nothing but runs to nothing but different bytes.
            for values in [1u8, 2, 3, 5, 255] {
                seed += 1;
                let row: Vec<u8> = noise(length, seed).iter().map(|b| b % values).collect();
                let packed = pack(&row);
                assert_eq!(unpack(&packed), row, "{length} bytes of {values} values");
                assert!(
                    packed.len() <= length + length.div_ceil(128),
                    "{length} bytes of {values} values became {}",
                    packed.len()
                );
            }
        }
        // The worst there is for a run of three: a copy between every two.
        let row: Vec<u8> = (0..1000).flat_map(|n| [n as u8, 0, 0, 0]).collect();
        assert!(pack(&row).len() <= row.len() + row.len().div_ceil(128));
    }

    #[test]
    fn two_decoders_read_back_the_pixels_that_went_in() {
        for (width, height) in [
            (1, 1),
            (1, 2),
            (2, 1),
            (3, 5),
            (1, 9000),
            (43, 128),
            (127, 65),
            // Around where a strip has one row, two, and many.
            (1365, 7),
            (1366, 7),
            (2731, 3),
            (MAX_RASTER_SIDE_PX, 2),
        ] {
            let count = width as usize * height as usize * 3;
            let mixed: Vec<u8> = noise(count, 7).iter().map(|b| b / 100 * 100).collect();
            for samples in [vec![255; count], noise(count, 99), mixed] {
                let file = encode(&picture(&samples, width, height), MAX_TIFF_BYTES).unwrap();
                let decoded = decode(&file);
                assert_eq!((decoded.width, decoded.height), (width, height));
                assert!(decoded.rgb == samples, "{width} x {height}");
                assert!(
                    mupdf_rgb(&file) == (width, height, samples),
                    "{width} x {height}, read by MuPDF"
                );
            }
        }
    }

    #[test]
    fn a_file_has_only_the_tags_a_baseline_picture_must_have() {
        let samples = noise(200 * 100 * 3, 3);
        for (width, height) in [(1, 1), (200, 100)] {
            let decoded = decode(&encode(&picture(&samples, width, height), 1 << 20).unwrap());
            let numbers: Vec<u16> = decoded.tags.iter().map(|tag| tag.0).collect();
            assert_eq!(
                numbers,
                [256, 257, 258, 259, 262, 273, 277, 278, 279, 282, 283, 296]
            );
            // Not among them: DocumentName 269, ImageDescription 270, Make 271, Model 272,
            // Software 305, DateTime 306, Artist 315, HostComputer 316, Copyright 33432, XMP 700,
            // EXIF 34665, GPS 34853.
            assert_eq!(decoded.tag(282), [150, 1]);
            assert_eq!(decoded.tag(283), [150, 1]);
            assert_eq!(decoded.tag(296), [2], "inches");
        }
    }

    #[test]
    fn the_space_between_rows_is_not_part_of_the_picture() {
        // Two pixels a row, then two bytes that are no part of it; none after the last row.
        let samples = [
            1, 2, 3, 4, 5, 6, 99, 99, //
            7, 8, 9, 10, 11, 12, 99, 99, //
            13, 14, 15, 16, 17, 18,
        ];
        let padded = Picture {
            stride: 8,
            ..picture(&samples, 2, 3)
        };
        let decoded = decode(&encode(&padded, 1000).unwrap());
        assert_eq!(decoded.rgb, (1..=18).collect::<Vec<u8>>());
    }

    #[test]
    fn resolutions_are_fractions_in_their_lowest_terms() {
        for dpi in [72, 150, 300] {
            // As the worker gets it: a scale, in 32 bits.
            let scale = dpi as f32 / 72.0;
            assert_eq!(resolution(f64::from(scale) * 72.0), Ok((dpi, 1)));
        }
        assert_eq!(resolution(37.5), Ok((75, 2)));
        assert_eq!(resolution(99.999), Ok((99_999, 1000)));
        // The smallest and the largest scale a page is drawn at.
        assert_eq!(resolution(0.72), Ok((18, 25)));
        assert_eq!(resolution(64.0 * 72.0), Ok((4608, 1)));
        for wrong in [
            0.0,
            0.0004,
            -72.0,
            1e10,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            assert_eq!(resolution(wrong), Err(Error::Invalid), "{wrong}");
        }
    }

    #[test]
    fn what_is_not_a_picture_is_refused() {
        let samples = [0; 60];
        assert!(encode(&picture(&samples, 4, 5), 1000).is_ok());
        for (width, height) in [
            (0, 5),
            (4, 0),
            (4, 6),
            (5, 5),
            (u32::MAX, 1),
            (1, u32::MAX),
            (u32::MAX, u32::MAX),
        ] {
            assert_eq!(
                encode(&picture(&samples, width, height), 1000),
                Err(Error::Invalid),
                "{width} x {height}"
            );
        }
        // A stride shorter than a row, and one that goes past any address.
        for stride in [0, 11, usize::MAX] {
            let wrong = Picture {
                stride,
                ..picture(&samples, 4, 5)
            };
            assert_eq!(encode(&wrong, 1000), Err(Error::Invalid), "{stride}");
        }
    }

    #[test]
    fn packing_stops_at_the_row_that_passes_the_limit() {
        // Rows of 300 bytes that cannot be packed take 303 bytes each: the fourth passes 1000.
        let samples: Vec<u8> = (0..300 * 90).map(|i| (i % 251) as u8).collect();
        let mut out = Vec::new();
        assert_eq!(
            pack_strips(&picture(&samples, 100, 90), 300, 30, 1000, &mut out),
            Err(Error::TooLarge)
        );
        assert_eq!(out.len(), 4 * 303);
    }

    #[test]
    fn a_file_is_never_larger_than_its_limit() {
        // Several strips, so that the limit is met in the rows, in the tables and at the end.
        let samples = noise(100 * 90 * 3, 5);
        let whole = encode(&picture(&samples, 100, 90), usize::MAX).unwrap();
        assert!(decode(&whole).tag(273).len() > 1);
        assert_eq!(
            encode(&picture(&samples, 100, 90), whole.len()),
            Ok(whole.clone())
        );
        for limit in [0, 8, 5000, 27_100, whole.len() - 160, whole.len() - 1] {
            assert_eq!(
                encode(&picture(&samples, 100, 90), limit),
                Err(Error::TooLarge),
                "{limit}"
            );
        }
    }

    #[test]
    fn the_largest_page_fits_even_when_nothing_in_it_can_be_packed() {
        // As tall as a page can be: a strip for every row, so the longest tables too.
        let (width, height) = (MAX_RASTER_PIXELS / MAX_RASTER_SIDE_PX, MAX_RASTER_SIDE_PX);
        let samples = noise(width as usize * height as usize * 3, 11);
        let file = encode(&picture(&samples, width, height), MAX_TIFF_BYTES).unwrap();
        assert!(file.len() > samples.len(), "noise does not pack");
        let decoded = decode(&file);
        assert_eq!(decoded.tag(273).len(), height as usize);
        assert!(decoded.rgb == samples);
    }
}
