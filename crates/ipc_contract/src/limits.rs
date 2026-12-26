//! Upper bounds for everything that crosses a process boundary.
//!
//! The worker parses untrusted PDFs, so the main process treats its output as untrusted too:
//! every count, size and string is checked against these limits (see [`crate::validate`]).
//! The frontend receives the same numbers through the generated `LIMITS` constant.

/// Largest frame (length prefix excluded) either side will read or write.
/// Sized for one maximum raster plus message overhead.
pub const MAX_FRAME_BYTES: usize = 80 * 1024 * 1024;

/// Maximum number of pages in a document.
pub const MAX_PAGE_COUNT: u32 = 100_000;

/// Largest document the worker opens, and largest file it writes when saving (ADR 0013).
pub const MAX_DOCUMENT_BYTES: u64 = 512 * 1024 * 1024;

/// Largest file whose pages are inserted into a document (B2-06), and largest plain copy of it
/// the worker gives back: the main process keeps the copy in memory for as long as an edit uses
/// it, and it goes to the worker again with every replay of that edit.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024 * 1024;

/// Most bytes of such copies one document keeps (B2-06), and most bytes of clean copies a
/// multi-file merge keeps in its worker (B5-03, ADR 0032).
pub const MAX_SOURCES_BYTES: usize = 128 * 1024 * 1024;

/// Most source PDFs combined in one multi-file merge (B5-03, ADR 0032; validated by POC).
pub const MAX_MERGE_SOURCES: usize = 100;

/// Sanity bound for a page side in PDF points. Memory is bounded by the raster limits below,
/// this only rejects absurd values (the PDF spec allows 14 400 units, scaled by `UserUnit`).
pub const MAX_PAGE_SIDE_PT: f32 = 1_000_000.0;

/// Minimum side of a link rectangle in PDF points (B6-03, Issue #588).
pub const MIN_LINK_SIDE_PT: f32 = 4.0;

/// Minimum side of a page after cropping in PDF points (B6-04).
pub const MIN_CROPPED_SIDE_PT: f32 = 36.0;

/// Render scale bounds (1.0 = 72 dpi, one PDF point per pixel).
pub const MIN_RENDER_SCALE: f32 = 0.01;
pub const MAX_RENDER_SCALE: f32 = 64.0;

/// Largest raster side in pixels.
pub const MAX_RASTER_SIDE_PX: u32 = 8192;

/// Largest raster area in pixels (4096 x 4096, i.e. 64 MiB of RGBA).
pub const MAX_RASTER_PIXELS: u32 = 4096 * 4096;

/// Largest side, in pixels, of a whole page at the scale of a region drawn from it (B3-09): far
/// beyond the raster limits, which bound the region, while MuPDF's coordinates stay exact.
pub const MAX_REGION_PAGE_SIDE_PX: u32 = 1 << 20;

/// Outline limits. Longer outlines are truncated by the worker and flagged as such.
pub const MAX_OUTLINE_ITEMS: u32 = 10_000;
pub const MAX_OUTLINE_DEPTH: u16 = 64;

/// Upper bounds for reading the /PageLabels number tree (B5-07, Issue #444).
pub const MAX_PAGE_LABEL_NODES: usize = 256;
pub const MAX_PAGE_LABEL_DEPTH: usize = 16;
/// Maximum number of `/Kids` and `/Nums` items inspected across the entire page label tree (B5-07, Issue #444).
///
/// In a well-formed page label tree, one `/Nums` array entry exists per label range, and each entry
/// consists of a page index and a label dictionary (2 array items). Bounded by 2 * [`MAX_PAGE_COUNT`],
/// which allows any valid document up to the maximum page count while bounding memory and iteration.
pub const MAX_PAGE_LABEL_ITEMS: usize = 2 * MAX_PAGE_COUNT as usize;
/// Maximum length of a single page label (UTF-8 bytes, B5-07).
pub const MAX_PAGE_LABEL_BYTES: usize = 64;

/// Maximum links reported for one page.
pub const MAX_LINKS_PER_PAGE: u32 = 2_000;

/// Maximum length of a URI taken from a PDF (UTF-8 bytes).
pub const MAX_URI_BYTES: u32 = 32_768;

/// Most web addresses of remote references one document lists (B3-08, ADR 0022). They are
/// opened one at a time by hand, so a longer list would only be longer.
pub const MAX_REMOTE_ADDRESSES: u32 = 32;

/// Maximum length of short text taken from a PDF: outline titles, blocked action targets.
pub const MAX_TEXT_BYTES: u32 = 1_024;

/// Maximum length of a document password (UTF-8 bytes, MVP-16). PDF itself uses at most 127.
pub const MAX_PASSWORD_BYTES: u32 = 1_024;

/// Longest password a copy is encrypted with (UTF-8 bytes, B2-15): what the PDF standard allows,
/// and the size of the buffers MuPDF keeps it in. A password an opened document takes can be longer
/// (`MAX_PASSWORD_BYTES`): only the first 127 bytes of a longer one count in the standard's
/// algorithms, which the user would not expect.
pub const MAX_NEW_PASSWORD_BYTES: u32 = 127;

/// Maximum length of a search query (UTF-8 bytes).
pub const MAX_QUERY_BYTES: u32 = 1_024;

/// Search stops after this many hits and reports `truncated`.
pub const MAX_SEARCH_HITS: u32 = 10_000;

/// Largest memory one document's text cache may hold in the worker (Issue #242, D1 Option A).
/// Each character takes ~36 bytes (`char` 4 + `Quad` 32); in `large-text-1000-pages.pdf`, each page
/// has ~2,000 characters (~72 KB). Each document has its own worker process (job limit 2 GiB), so
/// 256 MiB is the extra usage budget for a single worker, which easily holds all 1,000 pages (and
/// even a 1,000-page document with ~5,000 characters per page). If exceeded, the worker stops caching
/// further pages and falls back to on-demand page-by-page extraction without exhausting worker memory.
pub const MAX_TEXT_CACHE_BYTES: usize = 256 * 1024 * 1024;

/// Maximum quads for one hit (a hit spanning several lines has one quad per line).
pub const MAX_QUADS_PER_HIT: u32 = 64;

/// Most characters of one page's text sent for selecting and copying (MVP-15). A normal page
/// has a few thousand; a page with more is cut off and flagged.
pub const MAX_PAGE_TEXT_CHARS: u32 = 100_000;

/// Most blocks of one page sent for a Markdown export (ADR 0040, #855); their text together is
/// capped at `MAX_PAGE_TEXT_CHARS`. A page of a book has a few dozen; a page with more is cut off
/// and flagged.
pub const MAX_PAGE_BLOCKS: u32 = 2_000;

/// Maximum length of an error message or detail string (UTF-8 bytes).
pub const MAX_ERROR_MESSAGE_BYTES: u32 = 1_024;

/// Maximum length of a document display name (file name only, never a path).
pub const MAX_DISPLAY_NAME_BYTES: u32 = 1_024;

/// Maximum number of tabs in the window (MVP-14, ADR 0012). Each open document has its own
/// worker process, so this also bounds the number of workers.
pub const MAX_TABS: u32 = 20;

/// Maximum number of recently opened files kept and listed (#73, spec §3).
pub const MAX_RECENT_FILES: u32 = 20;

/// Most documents the text index keeps (B3-21, ADR 0026); the ones opened longest ago go first.
pub const MAX_INDEX_DOCUMENTS: u32 = 2_000;

/// Most bytes the text index takes on disk, encrypted (B3-21).
pub const MAX_INDEX_BYTES: u64 = 256 * 1024 * 1024;

/// Most bytes of text the index keeps of one document; the pages after that are left out (B3-21).
pub const MAX_INDEX_DOCUMENT_TEXT_BYTES: usize = 16 * 1024 * 1024;

/// Most pages with hits a result of the text index lists for one document (B3-21).
pub const MAX_INDEX_PAGES_PER_DOCUMENT: u32 = 20;

/// Most characters of text shown before and after a hit in a result of the text index (B3-21).
pub const MAX_INDEX_SNIPPET_CHARS: u32 = 40;

/// Most files kept on the list of files marked as sensitive on this computer (B3-05, ADR 0004).
/// Marking one more drops the oldest entry from the list; the mark stays in its file.
pub const MAX_SENSITIVE_FILES: u32 = 1_000;

/// Most text one copy from a sensitive document puts on the clipboard (B3-05), in UTF-8 bytes:
/// the main process writes it, so it crosses the IPC. About five million Chinese characters.
pub const MAX_CLIPBOARD_TEXT_BYTES: u32 = 16 * 1024 * 1024;

/// Most edits kept for undo between two saves (B2-05); another one is refused until the
/// document is saved. Also bounds the edits of one `WorkerRequest::Revert`.
pub const MAX_UNDO_EDITS: u32 = 1_000;

/// Maximum number of pages one export writes (B2-04).
pub const MAX_EXPORT_PAGES: u32 = 1_000;

/// Most characters of a watermark's words (B3-04).
pub const MAX_WATERMARK_CHARS: usize = 100;

/// Smallest and largest size of a watermark's words, in points (B3-04).
pub const MIN_WATERMARK_SIZE_PT: f32 = 8.0;
pub const MAX_WATERMARK_SIZE_PT: f32 = 200.0;

/// Narrowest and widest a watermark's picture is drawn, in points (B3-04).
pub const MIN_WATERMARK_WIDTH_PT: f32 = 16.0;
pub const MAX_WATERMARK_WIDTH_PT: f32 = 1_200.0;

/// Least opacity of a watermark, in percent (B3-04): fainter than this, it would not be seen.
pub const MIN_WATERMARK_OPACITY: u8 = 5;

/// Smallest and largest size of page marks, in points (B3-16).
pub const MIN_PAGE_MARK_SIZE_PT: f32 = 6.0;
pub const MAX_PAGE_MARK_SIZE_PT: f32 = 72.0;

/// Smallest and largest margin from the page edge for page marks, in points (B3-16).
pub const MIN_PAGE_MARK_MARGIN_PT: f32 = 0.0;
pub const MAX_PAGE_MARK_MARGIN_PT: f32 = 144.0;

/// Most characters of a header, footer, or page number custom prefix/suffix (B3-16).
pub const MAX_PAGE_MARK_CHARS: usize = 100;

/// Most characters of one fixed segment (`before`, `middle`, or `after`) in a localized
/// page number format sent to the worker (ADR 0029, #684).
pub const MAX_PAGE_NUMBER_PART_CHARS: usize = 32;

/// Most characters of a Bates prefix (B3-16).
pub const MAX_BATES_PREFIX_CHARS: usize = 32;

/// Smallest and largest number of digits in a Bates number (B3-16).
pub const MIN_BATES_DIGITS: u8 = 1;
pub const MAX_BATES_DIGITS: u8 = 12;

/// Maximum number of pages in a custom page mark range (B3-16).
pub const MAX_PAGE_MARK_PAGES: usize = 10_000;
/// Most files one batch takes (B3-04).
pub const MAX_BATCH_FILES: u32 = 500;

/// Most files one split writes (B2-06). The pages of a PDF export are not rendered or read one by
/// one, so a split may take as many pages as a document has, but not make a thousand and one files.
pub const MAX_SPLIT_FILES: u32 = 1_000;

/// Most quadrilaterals one highlighter mark covers (B2-07), on all its pages: one per line of
/// selected text.
pub const MAX_ANNOTATION_QUADS: u32 = 1_000;

/// Most pages one highlighter mark spans (B2-07).
pub const MAX_HIGHLIGHT_PAGES: u32 = 100;

/// Longest text of a note (B2-07), in UTF-8 bytes; also the most of a note's text the worker
/// reports.
pub const MAX_NOTE_TEXT_BYTES: u32 = 4_096;

/// Deepest `/IRT` reply chain followed before falling back to a standalone note (B5-08, ADR 0035).
pub const MAX_REPLY_DEPTH: u32 = 64;

/// Longest display name written into `/T` of newly created annotations and replies, in Unicode
/// scalar values (B5-08, ADR 0035).
pub const MAX_AUTHOR_NAME_CHARS: usize = 64;

/// Most bytes the text of a text box has (B2-28, ADR 0018): about 1,300 Chinese characters.
pub const MAX_TEXT_BOX_BYTES: usize = 4_096;

/// Largest and smallest size a text box sets its text in, in points (B2-28).
pub const MAX_TEXT_BOX_SIZE: f32 = 288.0;
pub const MIN_TEXT_BOX_SIZE: f32 = 4.0;

/// Largest subset of a font a text box keeps (B2-28): the glyphs of up to `MAX_TEXT_BOX_BYTES` of
/// text. A subset of a CJK font is a few hundred bytes a glyph; the crash recovery journal that
/// holds it is 4 MiB.
pub const MAX_TEXT_BOX_SUBSET_BYTES: usize = 2 * 1024 * 1024;

/// Most different characters in the text of a text box: one for each byte of the text, at most.
pub const MAX_TEXT_BOX_GLYPHS: usize = MAX_TEXT_BOX_BYTES;

/// Most text boxes prepared in one batch request (B3-23, Issue #381).
///
/// Bounding to 200 keeps each request's memory and execution time well below the 30-second worker
/// timeout (~90 ms in release on Windows with Microsoft JhengHei) while keeping IPC overhead
/// minimal.
pub const MAX_PREPARE_TEXT_BOXES: usize = 200;

/// Largest total text size across all text boxes in one batch request (Issue #381).
///
/// Equal to `MAX_PREPARE_TEXT_BOXES * MAX_TEXT_BOX_BYTES` (800 KiB).
pub const MAX_PREPARE_TEXT_BOXES_TEXT_BYTES: usize = MAX_PREPARE_TEXT_BOXES * MAX_TEXT_BOX_BYTES;

/// Largest total size of font subsets returned in one batch text box preparation response
/// (Issue #381). Well below the 80 MiB frame limit.
pub const MAX_PREPARE_TEXT_BOXES_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Most strokes one pen drawing has (B2-08): a stroke is one press of the pen to its release.
pub const MAX_INK_STROKES: u32 = 256;

/// Most points one pen drawing has, on all its strokes (B2-08). The page thins what the pen
/// reports (a point every few pixels is plenty), so a drawing seldom has a tenth of this.
pub const MAX_INK_POINTS: u32 = 20_000;

/// Largest picture file a custom stamp is made from (B2-08), in bytes; the worker reads no more.
pub const MAX_STAMP_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Most pixels such a picture may have (B2-08). It is decoded in the worker, four bytes a pixel
/// at most; what is larger is refused before any pixel is decoded.
pub const MAX_STAMP_SOURCE_PIXELS: u64 = 16 * 1024 * 1024;

/// Longest side such a picture may have (B2-08), in pixels.
pub const MAX_STAMP_SOURCE_SIDE_PX: u32 = 8_192;

/// The picture a stamp is made of is shrunk until neither side is longer than this (B2-08), in
/// pixels: a stamp is a few centimeters wide.
pub const MAX_STAMP_SIDE_PX: u32 = 1_024;

/// Most bytes of the PNG file of a stamp picture (B2-08), below the frame limit; also what a
/// stamp edit carries. A picture this large still fits the crash recovery journal (4 MiB, B2-13)
/// with its edits, written as hex text twice as large.
pub const MAX_STAMP_PNG_BYTES: usize = 1024 * 1024;

/// Maximum number of saved signature images kept on this computer (B6-02).
pub const MAX_SIGNATURE_IMAGES: usize = 10;

/// Maximum size of an encrypted signature image file on disk (B6-02).
pub const MAX_SIGNATURE_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Least a stamp or any annotation the app moves or resizes may measure on each side (B2-08), in
/// points: smaller than that it cannot be seen or grabbed.
pub const MIN_ANNOTATION_SIDE_PT: f32 = 8.0;

/// Most vertices a polygon or polyline annotation may have (B7-10).
pub const MAX_SHAPE_VERTICES: u32 = 1_000;

/// How far, in degrees, a picture may be turned to either way (B3-01): a full turn.
pub const MAX_PICTURE_ANGLE_DEGREES: f32 = 360.0;

/// Least a compressed copy may shrink the pictures to (B3-01), the longer side in pixels:
/// smaller than that there would be nothing to look at.
pub const MIN_COMPRESS_SIDE_PX: u32 = 256;

/// Most it may be asked to (B3-01): above what any picture of a document has.
pub const MAX_COMPRESS_SIDE_PX: u32 = 16_384;

/// Most pictures a compressed copy may say it looked at (B3-01): above what a document can hold.
pub const MAX_IMAGES_PER_DOCUMENT: u32 = 10_000_000;

/// Most files a PDF may be made of (B3-03): pictures, a page each.
pub const MAX_CREATE_SOURCES: usize = 200;

/// Most annotations reported for one page (B2-07); the rest are not listed.
pub const MAX_ANNOTATIONS_PER_PAGE: u32 = 2_000;

/// Most annotations brought along when pages of another file are inserted (B3-23, ADR 0019):
/// protects worker memory and responsiveness when merging files with pathological annotation
/// counts. Annotations beyond this limit are skipped.
pub const MAX_SOURCE_ANNOTATIONS: u32 = 10_000;

/// Most text boxes brought along when pages of another file are inserted (B3-23, ADR 0019, Issue #381):
/// preparing text box models in the main process requires font shaping and font subsetting in the
/// worker via IPC. Grouping text boxes by font into batch requests of up to `MAX_PREPARE_TEXT_BOXES` (200)
/// transfers font data (e.g. ~21 MB for Microsoft JhengHei) once per batch instead of once per box.
/// In release mode, preparing 200 text boxes in one request takes ~90 ms. With 1,000 text boxes
/// and all 6 fallback fonts failing (worst-case 30 requests), total time is ~2.7 s, well within
/// the 10-second responsiveness target. Text boxes beyond this limit are skipped.
pub const MAX_SOURCE_TEXT_BOXES: u32 = 1_000;

/// Most form fields reported for one page (B2-09); the rest are not listed.
pub const MAX_FIELDS_PER_PAGE: u32 = 5_000;

/// Longest value of a form field (B2-09), in UTF-8 bytes; also the most of one the worker
/// reports (a field with more is shown but cannot be changed).
pub const MAX_FIELD_VALUE_BYTES: u32 = 16 * 1024;

/// Most choices of a combo box or list box (B2-09).
pub const MAX_FIELD_OPTIONS: u32 = 1_000;

/// Longest partial name (`/T`) or button export value (`/AS` on-state name) of a form field
/// (B7-05, #687, ADR 0030), in UTF-8 bytes. Matches `MAX_SIGNATURE_TEXT_BYTES` (256): plenty
/// for ASCII or Traditional Chinese field names while keeping hierarchical dotted names and
/// crash-recovery journals bounded.
pub const MAX_FIELD_NAME_BYTES: u32 = 256;

/// Longest tooltip (`/TU`) of a form field (B7-05, #687, ADR 0030), in UTF-8 bytes.
/// Matches `MAX_TEXT_BYTES` (1,024), which `FormField::validate` enforces on `FormField::label`.
pub const MAX_FIELD_TOOLTIP_BYTES: u32 = MAX_TEXT_BYTES;

/// Largest `/MaxLen` character limit accepted on a text field (B7-05, #687, ADR 0030).
/// Matches `MAX_FIELD_VALUE_BYTES` (16,384), since even ASCII values cannot exceed that byte
/// cap and `read_field` already clamps `/MaxLen` to `MAX_FIELD_VALUE_BYTES`.
pub const MAX_FIELD_MAX_LEN: u32 = MAX_FIELD_VALUE_BYTES;

/// Smallest width or height of a form field widget in PDF points (B7-05, #687, ADR 0030).
/// Matches `MIN_ANNOTATION_SIDE_PT` (8 pt): smaller widgets cannot be seen or grabbed.
pub const MIN_FIELD_SIDE_PT: f32 = MIN_ANNOTATION_SIDE_PT;

/// Thinnest and thickest border (`/BS /W`) accepted on a form field widget, in points
/// (B7-05, #687, ADR 0030). `0.0` means no border; `12.0` covers decorative frames without
/// collapsing inner text padding.
pub const MIN_FIELD_BORDER_WIDTH_PT: f32 = 0.0;
pub const MAX_FIELD_BORDER_WIDTH_PT: f32 = 12.0;

/// Smallest and largest explicit font size in `/DA`, in points (B7-05, #687, ADR 0030).
/// `0.0` is also accepted for PDF auto-sizing (`0 Tf`); explicit sizes span 4–144 pt.
pub const MIN_FIELD_FONT_SIZE_PT: f32 = 4.0;
pub const MAX_FIELD_FONT_SIZE_PT: f32 = 144.0;

/// Most form fields suggested for one page, and most added by one `Edit::AddFields` (B9-09, #929).
/// More than any printed form has on a page; a page with more is `FieldDetection::TooComplex`.
pub const MAX_DETECTED_FIELDS: u32 = 200;

/// Most path segments of a page the worker looks at for form fields (B9-09, #929); the page is
/// `TooComplex` beyond it, as a technical drawing is.
pub const MAX_DETECTION_PATH_ITEMS: usize = 20_000;

/// Most straight lines and other drawn shapes kept of those segments, and most runs of words
/// (B9-09, #929).
pub const MAX_DETECTION_SHAPES: usize = 4_000;
pub const MAX_DETECTION_TEXT_RUNS: usize = 4_000;

/// Most comparisons made between lines, words and suggestions (B9-09, #929): bounds the time
/// (well under a second) whatever the page is made of.
pub const MAX_DETECTION_STEPS: usize = 40_000_000;

/// Longest field name made of a page's words, in characters, before a number that makes it
/// unique (B9-09, #929); with four-byte characters still within `MAX_FIELD_NAME_BYTES`.
pub const MAX_DETECTED_NAME_CHARS: usize = 40;

/// Most form fields exported in one form-data export (B9-05, #905, ADR 0042).
pub const MAX_FORM_DATA_FIELDS: u32 = 10_000;

/// Maximum combined UTF-8 bytes of all exported form field names and values (B9-05, #905, ADR 0042).
/// Matches `MAX_XFDF_BYTES` (16 MiB) and stays well below `MAX_FRAME_BYTES` (80 MiB).
pub const MAX_FORM_DATA_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Most bytes of script a form may have together for its scripts to be run (B3-07, #238, ADR 0021),
/// counted decompressed: the fields' keystroke, format, validate and calculate scripts and the
/// document's own. Over it they are never run.
pub const MAX_FORM_SCRIPT_BYTES: u32 = 1024 * 1024;

/// Most fields with scripts reported for one document (#238); a form with more has its scripts
/// treated as over the limits.
pub const MAX_SCRIPT_FIELDS: u32 = 10_000;

/// Most fields one form event may change (#238), the user's own included.
pub const MAX_CHANGED_FIELDS: u32 = 1_000;

/// Most text (values and what is shown for them, UTF-8 bytes) one form event may change (#238).
/// The recovery journal keeps it, and it is far below `MAX_FRAME_BYTES`.
pub const MAX_CHANGED_FIELDS_BYTES: u32 = 1024 * 1024;

/// How long the scripts of one form event may run before the worker is stopped (#238, ADR 0021).
pub const FORM_SCRIPT_TIMEOUT_MILLIS: u32 = 2_000;

/// Most signature fields one document has verified (B2-14, ADR 0014); the rest are not looked at,
/// and the report says so.
pub const MAX_SIGNATURES: u32 = 100;

/// Most empty signature fields listed for signing (B9-02, #902); the rest are not listed.
pub const MAX_EMPTY_SIGNATURE_FIELDS: u32 = 100;

/// Largest signature the worker verifies (B2-14): the bytes of its `/Contents` value, which the
/// file holds as hex text twice as long. A signature is a few kilobytes; one of this size has
/// little but padding or many certificates.
pub const MAX_SIGNATURE_CONTENTS_BYTES: usize = 1024 * 1024;

/// Longest text of a signature's field name or signer that the worker reports (B2-14), in
/// UTF-8 bytes.
pub const MAX_SIGNATURE_TEXT_BYTES: u32 = 256;

/// The room a signed copy keeps for its signature (B3-06, ADR 0020): `/Contents` holds this many
/// bytes, written as twice as many hexadecimal digits. A signature that needs more is refused,
/// never cut.
pub const SIGNATURE_RESERVE_BYTES: u32 = 32 * 1024;

/// Longest reason a signer gives for signing (B3-06), in UTF-8 bytes.
pub const MAX_SIGNING_REASON_BYTES: u32 = 256;

/// Largest certificate file read for signing (B3-06): a PKCS #12 file is a few kilobytes.
pub const MAX_CERTIFICATE_FILE_BYTES: u64 = 1024 * 1024;

/// Most certificates of the user's store listed for signing (B3-06); the rest are not listed.
pub const MAX_STORE_CERTIFICATES: usize = 100;

/// Maximum size of one exported PNG page (B2-04); below the frame limit.
pub const MAX_PNG_BYTES: usize = 64 * 1024 * 1024;

/// Maximum size of one exported JPEG page (#111); below the frame limit. A page at the largest
/// raster the worker makes stays well under it at the export quality.
pub const MAX_JPEG_BYTES: usize = 64 * 1024 * 1024;

/// Largest language data (a Tesseract `.traineddata` file) the app takes or the worker is sent
/// (B2-10, ADR 0015). The biggest of Tesseract's own files (the "best" models of Chinese and
/// Japanese) are under 60 MB.
pub const MAX_LANGUAGE_DATA_BYTES: usize = 64 * 1024 * 1024;

/// Largest font file the main process reads to give the worker (B2-27, ADR 0018): the same size
/// as language data. The CJK fonts of Windows are 5 to 30 MB.
pub const MAX_FONT_BYTES: usize = 64 * 1024 * 1024;

/// Longest name of a font in the list of fonts (B2-27), after it is made plain text.
pub const MAX_FONT_NAME_BYTES: usize = 128;

/// Most fonts the list holds (B2-27). A Windows with many families has a few hundred.
pub const MAX_FONTS: usize = 4_096;

/// Most fonts the user may import (B2-32, ADR 0018): each is up to `MAX_FONT_BYTES` in the app's data folder.
pub const MAX_IMPORTED_FONTS: usize = 50;

/// Longest name of a language for recognising text, such as `eng` or `chi_tra` (B2-10).
pub const MAX_LANGUAGE_NAME_BYTES: usize = 32;

/// Most pages the worker holds to recognise at once, waiting and being read (B2-10): a page drawn
/// for it is up to 16 MB.
pub const MAX_OCR_QUEUE: u32 = 4;

/// Most pages one `OcrPoll` reports (B2-10).
pub const MAX_OCR_RESULTS: u32 = 64;

/// Longest time one page may be given to be recognised (B2-10), in milliseconds.
pub const MAX_OCR_PAGE_MILLIS: u32 = 5 * 60 * 1000;

/// Most languages the user can import for recognising text (B2-10), besides those that come with
/// the app: each is up to `MAX_LANGUAGE_DATA_BYTES` in the app's data folder.
pub const MAX_IMPORTED_LANGUAGES: u32 = 20;

/// Most annotations a summary of a document's annotations lists (B3-18); the summary of a
/// document with more says it stops there.
pub const MAX_ANNOTATION_SUMMARY_ITEMS: u32 = 10_000;

/// Longest text of one annotation in a summary (B3-18), in UTF-8 bytes: what a highlighter mark
/// covers, or what a note or text box says.
pub const MAX_ANNOTATION_SUMMARY_TEXT_BYTES: u32 = 32 * 1024;

/// Most text in a summary of annotations in all (B3-18), in UTF-8 bytes; the summary says it
/// stops there.
pub const MAX_ANNOTATION_SUMMARY_TOTAL_BYTES: u32 = 4 * 1024 * 1024;

/// Most items of any category a sanitized copy reports having removed (B3-15).
pub const MAX_SANITIZED_ITEMS: u32 = 10_000_000;

/// Most personal data matches reported across the document (Issue #302). A document with
/// thousands of matches could overwhelm IPC buffers and UI rendering; 1,000 matches is plenty
/// for a user to review and batch redact. If exceeded, `has_more` is true.
pub const MAX_PERSONAL_DATA_MATCHES: u32 = 1_000;

/// Most rectangles one redaction group may have (B3-14, Issue #330): one per line a single
/// sensitive item (such as an ID or phone number) wraps across.
pub const MAX_REDACTION_GROUP_RECTS: usize = 16;

/// Longest custom keyword for personal data matching (Issue #302), in UTF-8 bytes.
pub const MAX_PERSONAL_DATA_KEYWORD_BYTES: usize = 1_024;

/// Longest masked preview string sent for one personal data match (Issue #302), in UTF-8 bytes.
pub const MAX_PERSONAL_DATA_PREVIEW_BYTES: usize = 128;

/// Most attachments reported for one document (B3-20, ADR 0025).
pub const MAX_ATTACHMENTS: u32 = 1_000;

/// Longest cleaned name of an attachment (B3-20, ADR 0025), in UTF-8 bytes.
pub const MAX_ATTACHMENT_NAME_BYTES: u32 = 255;

/// Longest cleaned description of an attachment (B3-20, ADR 0025), in UTF-8 bytes.
pub const MAX_ATTACHMENT_DESC_BYTES: u32 = 1_024;

/// Most pages compared between two documents in text diff (B3-24, E9).
/// A 2,000-page document extraction takes ~2-4s in the background thread without overwhelming
/// IPC channels or workers. Documents beyond this limit are capped and flagged as truncated.
pub const MAX_COMPARE_PAGES: u32 = 2_000;

/// Most token units held per document during text comparison (B3-24, E9).
/// 500,000 tokens easily covers over 1,000 dense pages (~500 words/page) while Myers slice diffing
/// finishes well within the time budget. Exceeding this marks the comparison as truncated.
pub const MAX_COMPARE_TOKENS: u32 = 500_000;

/// Most diff items reported to the frontend in a comparison result (B3-24, E9).
/// Sized to bound serialized JSON message size (< 256 KB) and maintain smooth UI list scrolling.
pub const MAX_COMPARE_DIFF_ITEMS: u32 = 2_000;

/// Longest text kept for a single diff hunk's deleted or inserted segment (B3-24, E9), in UTF-8 bytes.
/// Any hunk exceeding 4 KiB is truncated with an ellipsis indicator to prevent giant diffs from lagging IPC.
pub const MAX_COMPARE_TEXT_BYTES: u32 = 4 * 1024;

/// Maximum time in milliseconds allocated to the diffing algorithm before timing out (B3-24, E9).
/// Prevents adversarial or worst-case Myers quadratic paths from stalling the background thread.
pub const MAX_COMPARE_DEADLINE_MILLIS: u64 = 10_000;

/// Largest memory in bytes the main process keeps for caching the last comparison result (B3-24, E9).
/// Sized to hold full diff structures and document names for native export without recomputation.
pub const MAX_COMPARE_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum length of a document property text (title, author, subject, keywords, creator,
/// producer, font name, etc.) in UTF-8 bytes (B5-04).
pub const MAX_PROPERTY_TEXT_BYTES: usize = 1_024;

/// Maximum number of font entries reported for one document (B5-04).
pub const MAX_FONT_ENTRIES: u32 = 500;

/// Maximum number of indirect objects / resource nodes examined when traversing fonts (B5-04).
pub const MAX_FONT_RESOURCE_OBJECTS: usize = 10_000;

/// Maximum nesting depth of resource dictionaries and Form XObjects when traversing fonts (B5-04).
pub const MAX_FONT_RESOURCE_DEPTH: usize = 32;

/// Maximum time in milliseconds spent collecting fonts before returning partial results (B5-04).
pub const MAX_FONT_TIME_MILLIS: u64 = 2_000;

/// Deepest /Parent chain walked in the page tree when looking up inherited resources (B5-04).
pub const MAX_PAGE_PARENT_DEPTH: usize = 64;

/// Longest text sent in one `speak_text` call (B6-14, #599), in UTF-8 bytes.
/// The frontend splits each page or selection into chunks of at most 2,000 UTF-16 code units
/// (<= 6,000 UTF-8 bytes in the worst case); 16 KiB leaves headroom over one chunk while bounding
/// in-memory audio synthesis size, startup latency, and `stop()` wait time in the main process.
pub const MAX_SPEECH_TEXT_BYTES: u32 = 16 * 1024;

/// Slowest and fastest speaking rate accepted by Windows `SpeechSynthesizerOptions.SpeakingRate`
/// (B6-14, #599).
pub const MIN_SPEECH_RATE: f64 = 0.5;
pub const MAX_SPEECH_RATE: f64 = 6.0;

/// Longest opaque voice id string kept in settings or sent in `speak_text` (B6-14, #599).
pub const MAX_SPEECH_VOICE_ID_BYTES: u32 = 512;

/// Most installed offline voices reported by `get_speech_voices` (B6-14, #599).
pub const MAX_SPEECH_VOICES: u32 = 512;

/// Most editable `3 Tr` words returned for a single page (B7-12, #749, ADR 0036).
pub const MAX_RECOGNISED_WORDS_PER_PAGE: u32 = 20_000;

/// Longest recognised or corrected word text accepted or emitted per edit (B7-12, #749).
pub const MAX_RECOGNISED_WORD_BYTES: u32 = 4_096;

/// Most lines of page text `get_editable_lines` lists for one page (B7-13, #750, ADR 0036).
pub const MAX_EDITABLE_LINES_PER_PAGE: u32 = 20_000;

/// Longest line of page text listed, expected or written by "edit text", in UTF-8 bytes (B7-13,
/// #750). A longer line is not listed.
pub const MAX_EDITABLE_LINE_BYTES: u32 = 4_096;

/// Most OCR text lines carried in a memory-OCR `EditTextLine` edit and crash recovery journal
/// (ADR 0037, #751). Covers dense multi-column scans (50x a typical A4 page) while bounding
/// allocation and journal serialization well below `MAX_JOURNAL_BYTES` (4 MiB). Total characters
/// are additionally capped at `MAX_PAGE_TEXT_CHARS` (100,000).
pub const MAX_OCR_EDIT_LINES: u32 = 5_000;

/// Most layer entries returned from `/OCProperties /D /Order` (B5-05, Issue #442).
/// Further entries are omitted and `LayersResult::truncated` is set.
pub const MAX_LAYERS: u32 = 1_000;

/// Longest cleaned display name of one layer entry (Unicode scalar values, B5-05, Issue #442).
pub const MAX_LAYER_NAME_CHARS: u32 = 200;

/// Deepest nesting level reported for a layer entry in `/D /Order` (B5-05, Issue #442).
pub const MAX_LAYER_DEPTH: u32 = 64;

/// Maximum number of entries inspected in `/OCProperties` (`/OCGs`, `/D /ON`, `/D /OFF`,
/// `/D /Order`) when counting default-hidden layers (B5-05, Issue #442). When exceeded,
/// scanning stops and marks the count as truncated.
pub const MAX_LAYER_OCG_INSPECT: u32 = 10_000;

/// Number of fixed read-only accessibility checks reported for a document (B8-04, Issue #834).
pub const ACCESSIBILITY_CHECK_COUNT: u32 = 10;

/// Most failing 0-based page numbers listed for one check in an `AccessibilityReport`
/// (B8-04, Issue #834). Further failing pages are omitted and `pages_truncated` is set;
/// the failing count is still counted up to the traversal limit.
pub const MAX_ACCESSIBILITY_PAGES: u32 = 100;

/// Largest raw scanned image accepted for one page (B7-07, #689, ADR 0031, owner 2026-12-14
/// decision): enforced on actual bytes written to the in-memory `IStream` (`STG_E_MEDIUMFULL`)
/// and on the worker IPC frame. Fits comfortably inside `MAX_FRAME_BYTES` (80 MiB).
pub const MAX_SCAN_PAGE_BYTES: usize = 64 * 1024 * 1024;

/// Most unreleased raw scanned image bytes held in the main process at once (B7-07, #689,
/// ADR 0031, owner 2026-12-14 decision). Each page is freed as soon as the scan worker turns it
/// into a compressed single-page PDF.
pub const MAX_SCAN_BUFFER_BYTES: usize = 256 * 1024 * 1024;

/// Most scanned pages kept in one scan session (B7-07, #689, ADR 0031): same as
/// `MAX_CREATE_SOURCES`.
pub const MAX_SCAN_PAGES: usize = MAX_CREATE_SOURCES;

/// Maximum seconds allowed for a scanner to deliver one page before cancelling (B7-07, #689,
/// ADR 0031, owner 2026-12-14 decision).
pub const SCAN_PAGE_TIMEOUT_SECS: u64 = 300;

/// Most WIA scanner devices listed in one `scan_list_devices` call (B7-07, #689).
pub const MAX_SCAN_DEVICES: usize = 64;

/// Longest opaque WIA device id string accepted in `ScanStartArgs` (UTF-8 bytes, B7-07, #689).
pub const MAX_SCAN_DEVICE_ID_BYTES: usize = 512;

/// Longest cleaned display name or manufacturer of a scanner device (UTF-8 bytes, B7-07, #689).
pub const MAX_SCAN_DEVICE_NAME_BYTES: usize = 256;

/// Most distinct DPI choices reported per scanner source (B7-07, #689).
pub const MAX_SCAN_RESOLUTIONS: usize = 32;

/// Lowest and highest scan resolution in DPI accepted by the app and worker (B7-07, #689).
pub const MIN_SCAN_DPI: u32 = 50;
pub const MAX_SCAN_DPI: u32 = 2_400;

/// Longest side of a worker-rendered scanned page thumbnail in pixels (B7-07, #689, ADR 0031).
pub const MAX_SCAN_THUMBNAIL_SIDE_PX: u32 = 240;

/// Largest PNG thumbnail a scan worker may return for one scanned page (B7-07, #689).
pub const MAX_SCAN_THUMBNAIL_PNG_BYTES: usize = 1024 * 1024;

/// Largest XFDF file read for importing annotations (B5-10, #447, ADR 0033), in bytes.
/// Checked on the open file handle in the main process, read capped at `MAX_XFDF_BYTES + 1`,
/// and checked again by the worker.
pub const MAX_XFDF_BYTES: usize = 16 * 1024 * 1024;

/// Maximum XML element nesting depth accepted when parsing XFDF (B5-10, #447, ADR 0033).
pub const MAX_XFDF_DEPTH: usize = 32;

/// Largest projected crash-recovery journal size (in JSON bytes, including hex-encoded text box
/// font subsets) accepted for a single XFDF annotation import (B5-10, #447, ADR 0033).
/// Leaves 1 MiB headroom below the 4 MiB `MAX_JOURNAL_BYTES` limit.
pub const MAX_XFDF_IMPORT_BYTES: usize = 3 * 1024 * 1024;

/// Largest FDF, XFDF, XML or CSV file read for importing form data (B9-05, #905, ADR 0042), in
/// bytes: the same as an XFDF file of annotations. Checked on the open file handle in the main
/// process, and again by the worker.
pub const MAX_FORM_DATA_BYTES: usize = MAX_XFDF_BYTES;

/// Most dictionaries and arrays inside one another in an FDF file, and most fields inside one
/// another (B9-05, #905, ADR 0042): the same as the elements of an XFDF file.
pub const MAX_FDF_DEPTH: usize = MAX_XFDF_DEPTH;

/// Most PDF objects kept from an FDF file (B9-05, #905, ADR 0042). A field takes about five (its
/// dictionary, name, value, kids, and the reference to it); what the import does not read is not
/// kept and does not count.
pub const MAX_FDF_OBJECTS: usize = 200_000;

/// Most places (widgets) one form data import fills in, all its fields together (B9-05, #905).
pub const MAX_FORM_IMPORT_WIDGETS: u32 = 50_000;

/// Largest crash-recovery journal size (in JSON bytes) of the values of one form data import
/// (B9-05, #905, ADR 0042): the same as an import of annotations.
pub const MAX_FORM_IMPORT_BYTES: usize = MAX_XFDF_IMPORT_BYTES;
