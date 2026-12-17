//! Recognising the text of scanned pages (B2-10, ADR 0015) with the Tesseract that MuPDF builds
//! into the worker (an Artifex fork: LSTM only, no graphics), in the worker's own sandbox.
//! Nothing here opens a file or touches the network: the language data is given as bytes by the
//! main process and loaded from memory, and the page's pixels never leave the process.
//!
//! This is the one module that calls Tesseract's C API and the four functions of MuPDF that make
//! Leptonica (which Tesseract uses) allocate through a MuPDF context. All the `unsafe` of OCR is
//! here; each block says why it is sound.

#![allow(unsafe_code)]

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ipc_contract::limits::MAX_PAGE_TEXT_CHARS;
use thiserror::Error;

/// `TessOcrEngineMode::OEM_LSTM_ONLY`, `TessPageSegMode::PSM_AUTO`, the iterator levels
/// `RIL_BLOCK`, `RIL_PARA`, `RIL_TEXTLINE`, `RIL_WORD` and `RIL_SYMBOL`, and
/// `WRITING_DIRECTION_TOP_TO_BOTTOM` (`capi.h` and `publictypes.h`).
const OEM_LSTM_ONLY: c_int = 1;
const PSM_AUTO: c_int = 3;
const RIL_BLOCK: c_int = 0;
const RIL_PARA: c_int = 1;
const RIL_TEXTLINE: c_int = 2;
const RIL_WORD: c_int = 3;
const RIL_SYMBOL: c_int = 4;
const WRITING_DIRECTION_TOP_TO_BOTTOM: c_int = 2;

/// The MuPDF version a context is made for: MuPDF 1.28.7 from fork. A MuPDF that is not
/// this one refuses the context (the version check of `fz_new_context_imp`), and the tests of
/// this module then fail: that is how a MuPDF upgrade is told to look at OCR again (ADR 0015).
const FZ_VERSION: &CStr = c"1.28.7";
/// How much the MuPDF context that Leptonica allocates through may keep (`FZ_STORE_DEFAULT`).
const STORE_BYTES: usize = 256 << 20;

/// The most pixels a picture is recognised at.
pub const MAX_OCR_PIXELS: u64 = 40_000_000;
/// The longest side of such a picture, in pixels.
pub const MAX_OCR_SIDE_PX: u32 = 12_000;
/// The most characters taken from one picture: a page of noise can have far more than any page of
/// text, which the text layer cuts off anyway (twice what it keeps shows that it was).
const MAX_RECOGNISED_CHARS: usize = 2 * MAX_PAGE_TEXT_CHARS as usize;

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("another recogniser exists: there is one at a time")]
    Busy,
    #[error("the recogniser could not be made: {0}")]
    Init(&'static str),
    #[error("the language data was refused")]
    LanguageData,
    #[error("the picture is empty or too large")]
    BadPicture,
    #[error("the recogniser gave no result")]
    NoResult,
    #[error("the recognition stopped before it was done: the time allowed ended")]
    Stopped,
    #[error("the recognition was cancelled")]
    Cancelled,
}

unsafe extern "C" {
    fn TessBaseAPICreate() -> *mut c_void;
    fn TessBaseAPIDelete(handle: *mut c_void);
    #[allow(clippy::too_many_arguments)]
    fn TessBaseAPIInit5(
        handle: *mut c_void,
        data: *const c_char,
        data_size: c_int,
        language: *const c_char,
        mode: c_int,
        configs: *mut *mut c_char,
        configs_size: c_int,
        vars_vec: *mut *mut c_char,
        vars_values: *mut *mut c_char,
        vars_vec_size: usize,
        set_only_non_debug_params: c_int,
    ) -> c_int;
    fn TessBaseAPISetPageSegMode(handle: *mut c_void, mode: c_int);
    fn TessBaseAPISetImage(
        handle: *mut c_void,
        imagedata: *const u8,
        width: c_int,
        height: c_int,
        bytes_per_pixel: c_int,
        bytes_per_line: c_int,
    );
    fn TessBaseAPISetSourceResolution(handle: *mut c_void, ppi: c_int);
    fn TessBaseAPIRecognize(handle: *mut c_void, monitor: *mut c_void) -> c_int;
    fn TessBaseAPIGetIterator(handle: *mut c_void) -> *mut c_void;
    fn TessBaseAPIClear(handle: *mut c_void);
    fn TessResultIteratorDelete(iterator: *mut c_void);
    fn TessResultIteratorGetPageIterator(iterator: *mut c_void) -> *mut c_void;
    fn TessResultIteratorGetUTF8Text(iterator: *const c_void, level: c_int) -> *mut c_char;
    fn TessResultIteratorNext(iterator: *mut c_void, level: c_int) -> c_int;
    fn TessPageIteratorIsAtBeginningOf(iterator: *const c_void, level: c_int) -> c_int;
    fn TessPageIteratorBoundingBox(
        iterator: *const c_void,
        level: c_int,
        left: *mut c_int,
        top: *mut c_int,
        right: *mut c_int,
        bottom: *mut c_int,
    ) -> c_int;
    fn TessPageIteratorOrientation(
        iterator: *mut c_void,
        orientation: *mut c_int,
        writing_direction: *mut c_int,
        textline_order: *mut c_int,
        deskew_angle: *mut f32,
    );
    fn TessDeleteText(text: *const c_char);
    fn TessMonitorCreate() -> *mut c_void;
    fn TessMonitorDelete(monitor: *mut c_void);
    fn TessMonitorSetDeadlineMSecs(monitor: *mut c_void, deadline: c_int);
    fn TessMonitorSetCancelFunc(
        monitor: *mut c_void,
        cancel: extern "C" fn(*mut c_void, c_int) -> bool,
    );
    fn TessMonitorSetCancelThis(monitor: *mut c_void, this: *mut c_void);

    fn fz_new_context_imp(
        alloc: *const c_void,
        locks: *const c_void,
        max_store: usize,
        version: *const c_char,
    ) -> *mut c_void;
    fn fz_drop_context(ctx: *mut c_void);
    fn fz_set_leptonica_mem(ctx: *mut c_void);
    fn fz_clear_leptonica_mem(ctx: *mut c_void);

    #[cfg(test)]
    fn TessBaseAPIGetLoadedLanguagesAsVector(handle: *const c_void) -> *mut *mut c_char;
    #[cfg(test)]
    fn TessDeleteTextArray(arr: *mut *mut c_char);
}

/// Lets the calling thread give way to the others: recognising a page is background work, and
/// the thread that answers the user's requests (renders above all) goes first.
pub fn lower_thread_priority() {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        const THREAD_PRIORITY_BELOW_NORMAL: i32 = -1;
        // SAFETY: no pointers; the handle is the pseudo handle of the calling thread, which is
        // always valid and needs no closing. Failing leaves the priority as it was.
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }
}

/// Whether a recogniser exists: MuPDF remembers the context Leptonica allocates through in one
/// global variable, so there is one at a time.
static IN_USE: AtomicBool = AtomicBool::new(false);

/// Lets go of `IN_USE` when dropped.
struct InUse;

impl Drop for InUse {
    fn drop(&mut self) {
        IN_USE.store(false, Ordering::Release);
    }
}

/// A MuPDF context that Leptonica allocates through while this lives.
struct LeptonicaMemory(*mut c_void);

impl LeptonicaMemory {
    fn new() -> Result<Self, OcrError> {
        // SAFETY: MuPDF's default allocator and locks, and the version that is linked.
        let ctx = unsafe {
            fz_new_context_imp(
                std::ptr::null(),
                std::ptr::null(),
                STORE_BYTES,
                FZ_VERSION.as_ptr(),
            )
        };
        if ctx.is_null() {
            return Err(OcrError::Init("no MuPDF context"));
        }
        // SAFETY: a live context, and no other recogniser has set one (`IN_USE`).
        unsafe { fz_set_leptonica_mem(ctx) };
        Ok(Self(ctx))
    }
}

impl Drop for LeptonicaMemory {
    fn drop(&mut self) {
        // SAFETY: set in `new` and cleared once, after Tesseract and so every Leptonica object
        // are gone (`Recogniser` drops its fields in the order that says so); the context is
        // dropped once.
        unsafe {
            fz_clear_leptonica_mem(self.0);
            fz_drop_context(self.0);
        }
    }
}

/// Owns a `TessBaseAPI`.
struct Api(*mut c_void);

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: created by TessBaseAPICreate and deleted once.
        unsafe { TessBaseAPIDelete(self.0) };
    }
}

/// Owns a `TessResultIterator`.
struct Results(*mut c_void);

impl Drop for Results {
    fn drop(&mut self) {
        // SAFETY: created by TessBaseAPIGetIterator and deleted once, before the picture is
        // cleared.
        unsafe { TessResultIteratorDelete(self.0) };
    }
}

/// Owns an `ETEXT_DESC`, which says when a recognition must stop.
struct Monitor(*mut c_void);

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: created by TessMonitorCreate and deleted once.
        unsafe { TessMonitorDelete(self.0) };
    }
}

/// One character recognised and where it is in the picture: pixels from its top left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OcrChar {
    pub ch: char,
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// A line of characters recognised, in reading order, spaces between its words included.
pub type OcrLine = Vec<OcrChar>;

/// Where a recognised line stands in the layout Tesseract found (`PSM_AUTO`, ADR 0040): it begins
/// one of the page's blocks of text, or a paragraph within a block, or goes on with the paragraph
/// of the line before it. A block begins a paragraph too, so the larger one is what is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LineStart {
    #[default]
    Continues,
    Paragraph,
    Block,
}

/// The lines recognised in a picture, in reading order, and where each begins: one
/// [`LineStart`] for each line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recognition {
    pub lines: Vec<OcrLine>,
    pub starts: Vec<LineStart>,
}

impl Recognition {
    /// Adds `line`, which Tesseract said begins as `start`. A line with no character is left out,
    /// and where it began goes to the next line kept, so that no paragraph is lost with it.
    fn push(&mut self, line: OcrLine, start: LineStart, carried: &mut LineStart) {
        let start = start.max(*carried);
        if line.is_empty() {
            *carried = start;
            return;
        }
        *carried = LineStart::Continues;
        self.lines.push(line);
        self.starts.push(start);
    }
}

/// Tesseract with one language's data, ready to recognise pictures one after another. There is
/// one at a time in a process.
pub struct Recogniser {
    // The fields drop in this order: Tesseract first, then the memory it used.
    api: Api,
    _memory: LeptonicaMemory,
    _in_use: InUse,
}

impl Recogniser {
    /// Loads `data`, the `.traineddata` of `language` ("eng", "chi_tra"...), from memory.
    pub fn new(language: &str, data: &[u8]) -> Result<Self, OcrError> {
        // Tesseract reads wherever the data says, and takes an empty buffer for a folder's name.
        if !ipc_contract::ocr::is_language_name(language)
            || ipc_contract::ocr::check_language_data(data).is_err()
        {
            return Err(OcrError::LanguageData);
        }
        if IN_USE.swap(true, Ordering::Acquire) {
            return Err(OcrError::Busy);
        }
        let in_use = InUse;
        let memory = LeptonicaMemory::new()?;
        let language = CString::new(language).map_err(|_| OcrError::Init("not a language name"))?;
        let size = c_int::try_from(data.len()).map_err(|_| OcrError::LanguageData)?;
        // SAFETY: no arguments; the handle is owned by `api` from here on.
        let handle = unsafe { TessBaseAPICreate() };
        if handle.is_null() {
            return Err(OcrError::Init("no recogniser"));
        }
        let api = Api(handle);
        // Override `tessedit_load_sublangs` to an empty string. Tesseract applies these
        // variables after reading the language's settings, overriding any value in the data;
        // the app supplies only one language's data at a time, from memory.
        let mut var_names = [c"tessedit_load_sublangs".as_ptr().cast_mut()];
        let mut var_values = [c"".as_ptr().cast_mut()];
        // SAFETY: `data` and `language` outlive the call, which copies what it keeps; one
        // variable is passed whose name and value outlive the call, which Tesseract only reads
        // and copies. No configs are passed.
        let initialised = unsafe {
            TessBaseAPIInit5(
                api.0,
                data.as_ptr().cast(),
                size,
                language.as_ptr(),
                OEM_LSTM_ONLY,
                std::ptr::null_mut(),
                0,
                var_names.as_mut_ptr(),
                var_values.as_mut_ptr(),
                1,
                0,
            )
        };
        if initialised != 0 {
            return Err(OcrError::LanguageData);
        }
        // SAFETY: a live handle.
        unsafe { TessBaseAPISetPageSegMode(api.0, PSM_AUTO) };
        Ok(Self {
            api,
            _memory: memory,
            _in_use: in_use,
        })
    }

    #[cfg(test)]
    pub(crate) fn loaded_languages(&self) -> Vec<String> {
        // SAFETY: `self.api.0` is a live handle. `TessBaseAPIGetLoadedLanguagesAsVector` returns
        // a null-terminated array of null-terminated C strings, allocated with `new[]` by
        // Tesseract's C API (`MakeTextArray` in capi.cpp); the strings are copied before
        // `TessDeleteTextArray` frees them with the matching `delete[]`.
        unsafe {
            let mut result = Vec::new();
            let arr = TessBaseAPIGetLoadedLanguagesAsVector(self.api.0);
            if !arr.is_null() {
                let mut ptr = arr;
                while !(*ptr).is_null() {
                    let s = CStr::from_ptr(*ptr).to_string_lossy().into_owned();
                    result.push(s);
                    ptr = ptr.add(1);
                }
                TessDeleteTextArray(arr);
            }
            result
        }
    }
}

impl Recogniser {
    /// Recognises the picture `grey` (8 bits a pixel, `width` x `height`, a row after another with
    /// no padding), drawn at `ppi` pixels an inch, in at most `time`: its lines, with the pixels
    /// of every character, and where its blocks and paragraphs begin. Another thread sets `cancel`
    /// to stop it early.
    pub fn recognise(
        &mut self,
        grey: &[u8],
        width: u32,
        height: u32,
        ppi: u32,
        time: Duration,
        cancel: &AtomicBool,
    ) -> Result<Recognition, OcrError> {
        if width == 0
            || height == 0
            || width > MAX_OCR_SIDE_PX
            || height > MAX_OCR_SIDE_PX
            || u64::from(width) * u64::from(height) > MAX_OCR_PIXELS
            || grey.len() as u64 != u64::from(width) * u64::from(height)
        {
            return Err(OcrError::BadPicture);
        }
        let w = c_int::try_from(width).map_err(|_| OcrError::BadPicture)?;
        let h = c_int::try_from(height).map_err(|_| OcrError::BadPicture)?;
        let deadline = c_int::try_from(time.as_millis()).unwrap_or(c_int::MAX);
        // SAFETY: a live handle; `grey` holds `w` x `h` bytes, one per pixel, and outlives the
        // recognition below, which reads it; the picture is cleared before this returns, so
        // nothing keeps the pointer.
        unsafe {
            TessBaseAPISetImage(self.api.0, grey.as_ptr(), w, h, 1, w);
            if let Ok(ppi) = c_int::try_from(ppi) {
                TessBaseAPISetSourceResolution(self.api.0, ppi);
            }
        }
        let lines = self.read_lines((w, h), deadline, cancel);
        // SAFETY: a live handle; frees the picture's data and the results (the iterator over
        // them was dropped in `read_lines`).
        unsafe { TessBaseAPIClear(self.api.0) };
        lines
    }

    fn read_lines(
        &mut self,
        image_size: (i32, i32),
        deadline: c_int,
        cancel: &AtomicBool,
    ) -> Result<Recognition, OcrError> {
        // SAFETY: no arguments; the monitor is owned by `monitor`.
        let raw = unsafe { TessMonitorCreate() };
        if raw.is_null() {
            return Err(OcrError::Init("no monitor"));
        }
        let monitor = Monitor(raw);
        // SAFETY: live handles; the deadline and the cancel flag are read while the recognition
        // runs, which `monitor` outlives, and `cancel` outlives both. `cancelled` only reads the
        // flag through a shared reference.
        let recognised = unsafe {
            TessMonitorSetDeadlineMSecs(monitor.0, deadline);
            TessMonitorSetCancelFunc(monitor.0, cancelled);
            TessMonitorSetCancelThis(monitor.0, std::ptr::from_ref(cancel).cast_mut().cast());
            TessBaseAPIRecognize(self.api.0, monitor.0)
        };
        if recognised != 0 {
            return Err(if cancel.load(Ordering::Relaxed) {
                OcrError::Cancelled
            } else {
                OcrError::Stopped
            });
        }
        // SAFETY: a live handle that has recognised a picture.
        let raw = unsafe { TessBaseAPIGetIterator(self.api.0) };
        if raw.is_null() {
            // Nothing on the page.
            return Ok(Recognition::default());
        }
        let results = Results(raw);
        // SAFETY: a live result iterator; its page iterator is the same object, not deleted
        // apart from it.
        let page = unsafe { TessResultIteratorGetPageIterator(results.0) };
        if page.is_null() {
            return Err(OcrError::NoResult);
        }
        let mut recognition = Recognition::default();
        // Where a line that was left out began, for the next line kept.
        let mut carried = LineStart::Continues;
        let mut current: Option<RawLine> = None;
        let mut committed_chars = 0;
        let mut pending_chars = 0;
        loop {
            // SAFETY: live iterators, at an element (`Next` below said so).
            let (new_line, new_word) = unsafe {
                (
                    TessPageIteratorIsAtBeginningOf(page, RIL_TEXTLINE) != 0,
                    TessPageIteratorIsAtBeginningOf(page, RIL_WORD) != 0,
                )
            };
            if new_line || current.is_none() {
                if let Some(raw_line) = current.take() {
                    let built = layout_line(&raw_line, image_size);
                    committed_chars += built.len();
                    recognition.push(built, raw_line.start, &mut carried);
                    pending_chars = 0;
                }
                let vertical = is_vertical_line(page);
                let line_box = vertical.then(|| bounding_box(page, RIL_TEXTLINE)).flatten();
                current = Some(RawLine {
                    vertical,
                    line_box,
                    start: line_start(page),
                    symbols: Vec::new(),
                });
            }
            if let Some((text, rect)) = symbol(results.0, page) {
                pending_chars += text.chars().count() + usize::from(new_word);
                if let Some(raw_line) = current.as_mut() {
                    raw_line.symbols.push(RawSymbol {
                        text,
                        rect,
                        new_word,
                    });
                }
            }
            // SAFETY: a live result iterator.
            if committed_chars + pending_chars >= MAX_RECOGNISED_CHARS
                || unsafe { TessResultIteratorNext(results.0, RIL_SYMBOL) } == 0
            {
                break;
            }
        }
        if let Some(raw_line) = current.take() {
            recognition.push(
                layout_line(&raw_line, image_size),
                raw_line.start,
                &mut carried,
            );
        }
        Ok(recognition)
    }
}

type Rect = (i32, i32, i32, i32);

/// Tesseract asks now and then (every word) whether to go on: not once `this`, the flag that was
/// given to `recognise`, is set.
extern "C" fn cancelled(this: *mut c_void, _words: c_int) -> bool {
    // SAFETY: `this` is the `&AtomicBool` that `read_lines` set, which outlives the recognition
    // that calls this; only a shared reference is made.
    unsafe { &*this.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}

/// One symbol read from Tesseract within a text line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawSymbol {
    text: String,
    rect: Option<Rect>,
    new_word: bool,
}

/// One text line read from Tesseract before resolving character boxes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawLine {
    vertical: bool,
    line_box: Option<Rect>,
    /// Whether Tesseract's layout begins a block or a paragraph with it.
    start: LineStart,
    symbols: Vec<RawSymbol>,
}

/// Whether the line the page iterator is at (on its first symbol) begins a block of text or a
/// paragraph, in the layout Tesseract found.
fn line_start(page: *const c_void) -> LineStart {
    // SAFETY: a live page iterator, at an element (the caller's loop said so); only reads it.
    let (block, paragraph) = unsafe {
        (
            TessPageIteratorIsAtBeginningOf(page, RIL_BLOCK) != 0,
            TessPageIteratorIsAtBeginningOf(page, RIL_PARA) != 0,
        )
    };
    if block {
        LineStart::Block
    } else if paragraph {
        LineStart::Paragraph
    } else {
        LineStart::Continues
    }
}

/// The box `(left, top, right, bottom)` of the element at `level`, if Tesseract reports one.
fn bounding_box(page: *const c_void, level: c_int) -> Option<Rect> {
    let (mut left, mut top, mut right, mut bottom) = (0, 0, 0, 0);
    // SAFETY: a live page iterator and four integers of this frame.
    let found = unsafe {
        TessPageIteratorBoundingBox(page, level, &mut left, &mut top, &mut right, &mut bottom)
    };
    (found != 0 && right >= left && bottom >= top).then_some((left, top, right, bottom))
}

/// Whether the block the page iterator is in is written top to bottom.
fn is_vertical_line(page: *mut c_void) -> bool {
    let (mut orientation, mut writing_direction, mut textline_order, mut deskew_angle) =
        (0, 0, 0, 0.0_f32);
    // SAFETY: a live page iterator and four local outputs of this frame.
    unsafe {
        TessPageIteratorOrientation(
            page,
            &mut orientation,
            &mut writing_direction,
            &mut textline_order,
            &mut deskew_angle,
        );
    }
    writing_direction == WRITING_DIRECTION_TOP_TO_BOTTOM
}

/// The text and optional box `(left, top, right, bottom)` of the symbol the iterator is at.
fn symbol(results: *mut c_void, page: *mut c_void) -> Option<(String, Option<Rect>)> {
    // SAFETY: live iterators; the text is a NUL-terminated string Tesseract allocated, read once
    // and freed once.
    let text = unsafe {
        let raw = TessResultIteratorGetUTF8Text(results, RIL_SYMBOL);
        if raw.is_null() {
            return None;
        }
        let copy = CStr::from_ptr(raw).to_string_lossy().into_owned();
        TessDeleteText(raw);
        copy
    };
    Some((text, bounding_box(page, RIL_SYMBOL)))
}

/// Resolves the character boxes of one recognised line from Tesseract's boxes.
///
/// Horizontal lines keep Tesseract's per-symbol boxes unchanged. Vertical lines
/// (`WRITING_DIRECTION_TOP_TO_BOTTOM`) hit a bug in Tesseract 5.5.2's LSTM path:
/// `PAGE_RES_IT::ReplaceCurrentWord` stores `box_word` in rotated internal coordinates while
/// `PageIterator::BoundingBoxInternal` skips `re_rotation()` for `RIL_SYMBOL`, clamping negative
/// coordinates to `left = right = 0` and placing the column's x range into `top..bottom`.
/// `RIL_TEXTLINE` does apply `re_rotation()` and stays in real image coordinates, so whenever a
/// vertical line's symbol boxes are untrustworthy (zero width/height, outside the line box, or
/// not progressing downwards), the characters are spread top-to-bottom across `RIL_TEXTLINE`.
/// If `RIL_TEXTLINE` is also missing or degenerate, the line is dropped rather than emitting
/// misplaced boxes.
fn layout_line(raw: &RawLine, image_size: (i32, i32)) -> OcrLine {
    if !raw.vertical {
        return layout_horizontal_line(&raw.symbols);
    }
    layout_vertical_line(raw.line_box, &raw.symbols, image_size)
}

fn layout_horizontal_line(symbols: &[RawSymbol]) -> OcrLine {
    let mut line = OcrLine::new();
    for sym in symbols {
        let Some(rect) = sym.rect else {
            continue;
        };
        if sym.new_word
            && let Some(&before) = line.last()
            && let Some(first) = sym.text.chars().next()
            && let Some(space) = space_between(before, first, rect)
        {
            line.push(space);
        }
        spread(&sym.text, rect, &mut line);
    }
    line
}

fn is_valid_box((left, top, right, bottom): Rect, (width, height): (i32, i32)) -> bool {
    left >= 0 && top >= 0 && right <= width && bottom <= height && right > left && bottom > top
}

fn box_within((left, top, right, bottom): Rect, outer: Rect) -> bool {
    left >= outer.0 && top >= outer.1 && right <= outer.2 && bottom <= outer.3
}

/// Whether every non-empty symbol of a vertical line has a positive-area box inside the image
/// (and inside `line_box` when present) that advances top-to-bottom.
fn vertical_symbols_are_trustworthy(
    line_box: Option<Rect>,
    symbols: &[RawSymbol],
    image_size: (i32, i32),
) -> bool {
    if let Some(lb) = line_box
        && !is_valid_box(lb, image_size)
    {
        return false;
    }
    let mut first: Option<Rect> = None;
    let mut prev: Option<Rect> = None;
    let mut count = 0usize;
    for sym in symbols {
        if sym.text.is_empty() {
            continue;
        }
        let Some(rect) = sym.rect else {
            return false;
        };
        if !is_valid_box(rect, image_size) {
            return false;
        }
        if let Some(lb) = line_box
            && !box_within(rect, lb)
        {
            return false;
        }
        if let Some(previous) = prev
            && rect.1 < previous.1
        {
            return false;
        }
        first.get_or_insert(rect);
        prev = Some(rect);
        count += 1;
    }
    if count == 0 {
        return false;
    }
    if count >= 2
        && let (Some(first), Some(last)) = (first, prev)
    {
        let first_mid = i64::from(first.1) + i64::from(first.3);
        let last_mid = i64::from(last.1) + i64::from(last.3);
        if last_mid <= first_mid {
            return false;
        }
    }
    true
}

fn layout_vertical_line(
    line_box: Option<Rect>,
    symbols: &[RawSymbol],
    image_size: (i32, i32),
) -> OcrLine {
    if !symbols.iter().any(|sym| !sym.text.is_empty()) {
        return OcrLine::new();
    }
    if vertical_symbols_are_trustworthy(line_box, symbols, image_size) {
        let mut line = OcrLine::new();
        for sym in symbols {
            if sym.text.is_empty() {
                continue;
            }
            let Some(rect) = sym.rect else {
                continue;
            };
            if sym.new_word
                && let Some(&before) = line.last()
                && let Some(first) = sym.text.chars().next()
                && let Some(space) = vertical_space_between(before, first, rect)
            {
                line.push(space);
            }
            spread_vertical(&sym.text, rect, &mut line);
        }
        return line;
    }
    let Some(lb) = line_box.filter(|&lb| is_valid_box(lb, image_size)) else {
        return OcrLine::new();
    };
    let mut text = String::new();
    for sym in symbols {
        if sym.text.is_empty() {
            continue;
        }
        if sym.new_word
            && let Some(before) = text.chars().last()
            && let Some(first) = sym.text.chars().next()
            && !is_cjk(before)
            && !is_cjk(first)
        {
            text.push(' ');
        }
        text.push_str(&sym.text);
    }
    let mut line = OcrLine::new();
    if !text.is_empty() {
        spread_vertical(&text, lb, &mut line);
    }
    line
}

/// The vertical space between `before` and the first character of the next word in a vertical
/// line. Normal vertical CJK tracking can leave gaps roughly equal to a character's width, so
/// spaces between CJK words are suppressed unless the gap is at least twice the column width.
fn vertical_space_between(before: OcrChar, first: char, next: Rect) -> Option<OcrChar> {
    let width = (before.right - before.left).max(next.2 - next.0);
    let gap = next.1.saturating_sub(before.bottom);
    if (is_cjk(before.ch) || is_cjk(first)) && i64::from(gap) < i64::from(width) * 2 {
        return None;
    }
    Some(OcrChar {
        ch: ' ',
        left: before.left.min(next.0),
        top: before.bottom,
        right: before.right.max(next.2),
        bottom: next.1.max(before.bottom),
    })
}

/// The space between the character `before` and the first one of the next word, `first`, whose
/// box is `next`: as wide as the gap. Tesseract breaks Chinese, Japanese and Korean text into
/// "words" of a few characters, which are not apart: where one side is such a character, there is
/// a space only if the gap is as wide as a quarter of the line.
fn space_between(before: OcrChar, first: char, next: Rect) -> Option<OcrChar> {
    let height = (before.bottom - before.top).max(next.3 - next.1);
    let gap = next.0.saturating_sub(before.right);
    if (is_cjk(before.ch) || is_cjk(first)) && i64::from(gap) * 4 < i64::from(height) {
        return None;
    }
    Some(OcrChar {
        ch: ' ',
        left: before.right,
        top: before.top.min(next.1),
        right: next.0.max(before.right),
        bottom: before.bottom.max(next.3),
    })
}

/// Whether `c` is Chinese, Japanese or Korean script, or the punctuation written with it:
/// text in these is not spaced between words.
fn is_cjk(c: char) -> bool {
    matches!(u32::from(c),
        0x1100..=0x11FF       // Hangul Jamo
        | 0x2E80..=0x2FDF     // CJK radicals
        | 0x3000..=0x30FF     // CJK symbols and punctuation, Hiragana, Katakana
        | 0x3100..=0x312F     // Bopomofo
        | 0x3130..=0x318F     // Hangul compatibility Jamo
        | 0x31A0..=0x31FF     // Bopomofo extended, CJK strokes, Katakana extensions
        | 0x3400..=0x4DBF     // CJK extension A
        | 0x4E00..=0x9FFF     // CJK unified ideographs
        | 0xA960..=0xA97F     // Hangul Jamo extended A
        | 0xAC00..=0xD7FF     // Hangul syllables and Jamo extended B
        | 0xF900..=0xFAFF     // CJK compatibility ideographs
        | 0xFE30..=0xFE4F     // CJK compatibility forms
        | 0xFF00..=0xFFEF     // Halfwidth and fullwidth forms
        | 0x20000..=0x2FA1F   // CJK extensions B to F, compatibility supplement
        | 0x30000..=0x3134F   // CJK extension G
    )
}

/// Puts the characters of `text` into `line`, sharing the box among them (a symbol may be more
/// than one character: a ligature).
fn spread(text: &str, (left, top, right, bottom): Rect, line: &mut OcrLine) {
    let chars: Vec<char> = text.chars().collect();
    let count = i64::try_from(chars.len()).unwrap_or(i64::MAX).max(1);
    let width = i64::from(right) - i64::from(left);
    for (index, ch) in chars.into_iter().enumerate() {
        let index = i64::try_from(index).unwrap_or(0);
        let from = i64::from(left) + width * index / count;
        let to = i64::from(left) + width * (index + 1) / count;
        line.push(OcrChar {
            ch,
            left: i32::try_from(from).unwrap_or(left),
            top,
            right: i32::try_from(to).unwrap_or(right),
            bottom,
        });
    }
}

/// Puts the characters of `text` into `line`, sharing the box top-to-bottom among them while
/// keeping the column's width.
fn spread_vertical(text: &str, (left, top, right, bottom): Rect, line: &mut OcrLine) {
    let chars: Vec<char> = text.chars().collect();
    let count = i64::try_from(chars.len()).unwrap_or(i64::MAX).max(1);
    let height = i64::from(bottom) - i64::from(top);
    for (index, ch) in chars.into_iter().enumerate() {
        let index = i64::try_from(index).unwrap_or(0);
        let from = i64::from(top) + height * index / count;
        let to = i64::from(top) + height * (index + 1) / count;
        line.push(OcrChar {
            ch,
            left,
            top: i32::try_from(from).unwrap_or(top),
            right,
            bottom: i32::try_from(to).unwrap_or(bottom),
        });
    }
}

/// Recognisers are made one at a time in a process and tests run side by side: the ones that
/// make one take turns.
#[cfg(test)]
pub(crate) fn one_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    use mupdf::{Colorspace, Document, Matrix};

    use super::*;

    const DPI: u32 = 200;
    const TIME: Duration = Duration::from_secs(120);

    /// The language data the installer ships (src-tauri/resources/tessdata).
    pub(crate) fn traineddata(language: &str) -> Vec<u8> {
        let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../src-tauri/resources/tessdata")
            .join(format!("{language}.traineddata"));
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The first page of the corpus file `name`, in grey at [`DPI`], without its annotations:
    /// what the worker gives the recogniser.
    pub(crate) fn grey_page(name: &str) -> (Vec<u8>, u32, u32) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus")
            .join(name);
        let pdf = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let doc = Document::from_bytes(&pdf, "application/pdf").expect("open");
        let scale = DPI as f32 / 72.0;
        let pixmap = doc
            .load_page(0)
            .expect("page")
            .to_pixmap(
                &Matrix::new_scale(scale, scale),
                &Colorspace::device_gray(),
                false,
                false,
            )
            .expect("render");
        let (width, height) = (pixmap.width(), pixmap.height());
        let stride = usize::try_from(pixmap.stride()).expect("stride");
        let mut grey = Vec::with_capacity(width as usize * height as usize);
        for row in pixmap.samples().chunks_exact(stride) {
            grey.extend_from_slice(&row[..width as usize]);
        }
        (grey, width, height)
    }

    fn text_of(lines: &[OcrLine]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.iter().map(|c| c.ch).collect())
            .collect()
    }

    #[test]
    fn english_is_recognised_with_a_box_for_every_character() {
        let _turn = one_at_a_time();
        let (grey, width, height) = grey_page("benign/mixed-text-zh-en.pdf");
        let mut recogniser = Recogniser::new("eng", &traineddata("eng")).expect("english");
        let lines = recogniser
            .recognise(&grey, width, height, DPI, TIME, &AtomicBool::new(false))
            .expect("recognise")
            .lines;
        let text = text_of(&lines);
        assert!(
            text.contains(&"Privacy-first PDF Reader".to_owned()),
            "{text:?}"
        );
        for line in &lines {
            for c in line {
                assert!(c.left <= c.right && c.top <= c.bottom, "{c:?}");
                assert!(
                    c.left >= 0
                        && c.top >= 0
                        && c.right <= width as i32
                        && c.bottom <= height as i32,
                    "{c:?} is outside the {width} x {height} picture"
                );
            }
            // Left to right along a line.
            assert!(
                line.windows(2).all(|pair| pair[0].left <= pair[1].left),
                "{line:?}"
            );
        }
    }

    #[test]
    fn chinese_is_recognised_with_the_chinese_data() {
        let _turn = one_at_a_time();
        let (grey, width, height) = grey_page("benign/mixed-text-zh-en.pdf");
        let mut recogniser = Recogniser::new("chi_tra", &traineddata("chi_tra")).expect("chinese");
        let lines = recogniser
            .recognise(&grey, width, height, DPI, TIME, &AtomicBool::new(false))
            .expect("recognise")
            .lines;
        // The engine may put a space between Chinese characters.
        let text: Vec<String> = text_of(&lines)
            .iter()
            .map(|line| line.replace(' ', ""))
            .collect();
        assert!(
            text.iter().any(|line| line.contains("隱私優先的PDF閱讀器")),
            "{text:?}"
        );
    }

    #[test]
    fn a_blank_picture_has_no_lines() {
        let _turn = one_at_a_time();
        let mut recogniser = Recogniser::new("eng", &traineddata("eng")).expect("english");
        let white = vec![255u8; 400 * 300];
        let lines = recogniser
            .recognise(&white, 400, 300, DPI, TIME, &AtomicBool::new(false))
            .expect("recognise")
            .lines;
        assert!(lines.is_empty(), "{lines:?}");
    }

    #[test]
    fn pictures_that_do_not_fit_are_refused() {
        let _turn = one_at_a_time();
        let mut recogniser = Recogniser::new("eng", &traineddata("eng")).expect("english");
        let mut refused = |grey: &[u8], width: u32, height: u32| {
            matches!(
                recogniser.recognise(grey, width, height, DPI, TIME, &AtomicBool::new(false)),
                Err(OcrError::BadPicture)
            )
        };
        assert!(refused(&[], 0, 0));
        assert!(refused(&[0; 10], 4, 4), "fewer bytes than pixels");
        assert!(refused(&[0; 20], 4, 4), "more bytes than pixels");
        assert!(refused(&[0; 4], u32::MAX, 1));
    }

    #[test]
    fn language_data_that_is_not_language_data_is_refused() {
        let _turn = one_at_a_time();
        for data in [
            &[][..],
            &[0u8; 100][..],
            &[255u8; 1000][..],
            b"eng.traineddata",
        ] {
            assert!(
                matches!(Recogniser::new("eng", data), Err(OcrError::LanguageData)),
                "{} bytes",
                data.len()
            );
        }
        // Every refusal gave the recogniser back.
        Recogniser::new("eng", &traineddata("eng")).expect("english");
    }

    /// `data` rebuilt with entry `index` of its table changed by `change` (`None` is no entry).
    /// A `.traineddata` begins with the number of entries (i32) and an offset (i64, -1 for no
    /// entry) for each, little-endian; the entries follow in that order.
    fn with_entry(
        data: &[u8],
        index: usize,
        change: impl FnOnce(Option<Vec<u8>>) -> Option<Vec<u8>>,
    ) -> Vec<u8> {
        let count = usize::try_from(i32::from_le_bytes(data[..4].try_into().unwrap())).unwrap();
        let offset = |i: usize| i64::from_le_bytes(data[4 + 8 * i..12 + 8 * i].try_into().unwrap());
        let mut entries: Vec<Option<Vec<u8>>> = (0..count)
            .map(|i| {
                let start = usize::try_from(offset(i)).ok()?;
                let end = (i + 1..count)
                    .find_map(|j| usize::try_from(offset(j)).ok())
                    .unwrap_or(data.len());
                Some(data[start..end].to_vec())
            })
            .collect();
        entries[index] = change(entries[index].take());
        let mut out = data[..4].to_vec();
        let mut at = i64::try_from(4 + 8 * count).unwrap();
        for entry in &entries {
            let offset = match entry {
                Some(entry) => {
                    let begins = at;
                    at += i64::try_from(entry.len()).unwrap();
                    begins
                }
                None => -1,
            };
            out.extend_from_slice(&offset.to_le_bytes());
        }
        for entry in entries.iter().flatten() {
            out.extend_from_slice(entry);
        }
        out
    }

    #[test]
    fn language_data_with_a_broken_lstm_model_is_refused() {
        let _turn = one_at_a_time();
        let english = traineddata("eng");
        // Entry 17 is the LSTM model. Rebuilding the file without changing it keeps it working.
        Recogniser::new("eng", &with_entry(&english, 17, |entry| entry)).expect("rebuilt");
        // A model that cannot be read is refused (the upstream check that #577 applies).
        let broken = with_entry(&english, 17, |_| Some(vec![0; 8]));
        assert!(matches!(
            Recogniser::new("eng", &broken),
            Err(OcrError::LanguageData)
        ));
        Recogniser::new("eng", &english).expect("english");
    }

    #[test]
    fn a_second_recogniser_is_refused_while_the_first_lives() {
        let _turn = one_at_a_time();
        let first = Recogniser::new("eng", &traineddata("eng")).expect("english");
        assert!(matches!(
            Recogniser::new("eng", &traineddata("eng")),
            Err(OcrError::Busy)
        ));
        drop(first);
        Recogniser::new("eng", &traineddata("eng")).expect("english again");
    }

    #[test]
    fn a_page_that_is_cancelled_gives_nothing_and_the_next_one_is_recognised() {
        let _turn = one_at_a_time();
        let (grey, width, height) = grey_page("benign/mixed-text-zh-en.pdf");
        let mut recogniser = Recogniser::new("eng", &traineddata("eng")).expect("english");
        let cancelled =
            recogniser.recognise(&grey, width, height, DPI, TIME, &AtomicBool::new(true));
        assert!(
            matches!(cancelled, Err(OcrError::Cancelled)),
            "{cancelled:?}"
        );
        let lines = recogniser
            .recognise(&grey, width, height, DPI, TIME, &AtomicBool::new(false))
            .expect("recognise")
            .lines;
        assert!(text_of(&lines).contains(&"Privacy-first PDF Reader".to_owned()));
    }

    #[test]
    fn a_page_that_takes_too_long_is_stopped_and_the_next_one_is_recognised() {
        let _turn = one_at_a_time();
        let (grey, width, height) = grey_page("benign/mixed-text-zh-en.pdf");
        let mut recogniser = Recogniser::new("eng", &traineddata("eng")).expect("english");
        let stopped = recogniser.recognise(
            &grey,
            width,
            height,
            DPI,
            Duration::from_millis(1),
            &AtomicBool::new(false),
        );
        assert!(matches!(stopped, Err(OcrError::Stopped)), "{stopped:?}");
        let lines = recogniser
            .recognise(&grey, width, height, DPI, TIME, &AtomicBool::new(false))
            .expect("recognise")
            .lines;
        assert!(text_of(&lines).contains(&"Privacy-first PDF Reader".to_owned()));
    }

    struct RemoveOnDrop(std::path::PathBuf);

    impl Drop for RemoveOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `data` with entry 0 (the language's settings) replaced by `config`, or added. The table
    /// is the number of entries (i32), then an offset (i64, -1 for none) for each,
    /// little-endian; the entries follow in that order.
    fn with_language_config(data: &[u8], config: &[u8]) -> Vec<u8> {
        let count = usize::try_from(i32::from_le_bytes(data[..4].try_into().unwrap())).unwrap();
        let offset = |i: usize| i64::from_le_bytes(data[4 + 8 * i..12 + 8 * i].try_into().unwrap());
        let mut entries: Vec<Option<&[u8]>> = (0..count)
            .map(|i| {
                let start = usize::try_from(offset(i)).ok()?;
                let end = (i + 1..count)
                    .find_map(|j| usize::try_from(offset(j)).ok())
                    .unwrap_or(data.len());
                Some(&data[start..end])
            })
            .collect();
        entries[0] = Some(config);
        let mut out = data[..4].to_vec();
        let mut at = i64::try_from(4 + 8 * count).unwrap();
        for entry in &entries {
            let begins = entry.map_or(-1, |entry| {
                let begins = at;
                at += i64::try_from(entry.len()).unwrap();
                begins
            });
            out.extend_from_slice(&begins.to_le_bytes());
        }
        for entry in entries.iter().flatten() {
            out.extend_from_slice(entry);
        }
        out
    }

    #[test]
    fn language_data_that_names_other_languages_loads_only_itself() {
        let _turn = one_at_a_time();
        // Tesseract looks for the languages that `tessedit_load_sublangs` names in a folder
        // named after the language, under the working directory (the package's folder when
        // cargo runs the tests).
        let name = "sublangs581";
        let folder = std::env::current_dir().unwrap().join(name);
        let _remove = RemoveOnDrop(folder.clone());
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("chi_tra.traineddata"), traineddata("chi_tra")).unwrap();
        let data = with_language_config(&traineddata("eng"), b"tessedit_load_sublangs chi_tra\n");
        let recogniser = Recogniser::new(name, &data).expect("loads");
        assert_eq!(recogniser.loaded_languages(), [name]);
    }

    fn raw_symbol(text: &str, rect: Option<Rect>, new_word: bool) -> RawSymbol {
        RawSymbol {
            text: text.to_owned(),
            rect,
            new_word,
        }
    }

    #[test]
    fn vertical_line_with_zero_width_symbol_boxes_spreads_across_line_box() {
        // Mirrors Tesseract 5.5.2's output on `mixed.pdf` with `chi_tra_vert`: RIL_TEXTLINE is
        // in page coordinates while every RIL_SYMBOL has left = right = 0.
        let words = ["禁止", "攜帶", "飲料", "與", "食物"];
        let mut symbols = Vec::new();
        for word in words {
            for (idx, ch) in word.chars().enumerate() {
                symbols.push(raw_symbol(
                    &ch.to_string(),
                    Some((0, 1531, 0, 1594)),
                    idx == 0,
                ));
            }
        }
        let raw = RawLine {
            vertical: true,
            line_box: Some((624, 461, 665, 1034)),
            start: LineStart::Continues,
            symbols,
        };
        let line = layout_line(&raw, (1700, 2200));
        let text: String = line.iter().map(|c| c.ch).collect();
        assert_eq!(text, "禁止攜帶飲料與食物");
        assert_eq!(line.len(), 9);
        assert_eq!(line[0].top, 461);
        assert_eq!(line[8].bottom, 1034);
        for c in &line {
            assert_eq!((c.left, c.right), (624, 665));
            assert!(c.top < c.bottom, "{c:?}");
        }
        assert!(line.windows(2).all(|pair| pair[0].bottom == pair[1].top));

        let geometry = crate::ocr_worker::Geometry {
            x0: 0.0,
            y0: 0.0,
            pixels_per_point: 200.0 / 72.0,
            transform: None,
        };
        let page = crate::ocr_worker::page_text(&[line], geometry);
        assert_eq!(page.lines.len(), 1);
        let text_line = &page.lines[0];
        assert_eq!(text_line.text, "禁止攜帶飲料與食物");
        // Runs straight down along the column at x = [224.64, 239.40], y = [165.96, 372.24].
        assert_eq!(text_line.quad.ul.x, text_line.quad.ur.x);
        assert!(text_line.quad.ul.x > 220.0 && text_line.quad.ll.x > 220.0);
        assert!(text_line.quad.ul.x < 245.0 && text_line.quad.ll.x < 245.0);
        assert!((text_line.quad.ul.x - text_line.quad.ll.x).abs() > 14.0);
        assert!(text_line.quad.ur.y > text_line.quad.ul.y + 200.0);
        assert!(
            text_line.edges.windows(2).all(|pair| pair[1] > pair[0]),
            "{:?}",
            text_line.edges
        );
    }

    #[test]
    fn vertical_line_with_latin_words_inserts_space_between_words() {
        let raw = RawLine {
            vertical: true,
            line_box: Some((100, 200, 140, 400)),
            start: LineStart::Continues,
            symbols: vec![
                raw_symbol("P", Some((0, 500, 0, 540)), true),
                raw_symbol("D", Some((0, 500, 0, 540)), false),
                raw_symbol("F", Some((0, 500, 0, 540)), false),
                raw_symbol("O", Some((0, 500, 0, 540)), true),
                raw_symbol("K", Some((0, 500, 0, 540)), false),
            ],
        };
        let line = layout_line(&raw, (1000, 1000));
        let text: String = line.iter().map(|c| c.ch).collect();
        assert_eq!(text, "PDF OK");
        assert_eq!(line.len(), 6);
        for c in &line {
            assert_eq!((c.left, c.right), (100, 140));
            assert!(c.top < c.bottom, "{c:?}");
        }
        assert_eq!(line[0].top, 200);
        assert_eq!(line[5].bottom, 400);
    }

    #[test]
    fn vertical_line_with_symbol_outside_line_box_falls_back_to_line_box() {
        let raw = RawLine {
            vertical: true,
            line_box: Some((600, 400, 640, 600)),
            start: LineStart::Continues,
            symbols: vec![
                raw_symbol("甲", Some((10, 400, 50, 500)), true),
                raw_symbol("乙", Some((10, 500, 50, 600)), false),
            ],
        };
        let line = layout_line(&raw, (1000, 1000));
        assert_eq!(
            line,
            vec![
                OcrChar {
                    ch: '甲',
                    left: 600,
                    top: 400,
                    right: 640,
                    bottom: 500,
                },
                OcrChar {
                    ch: '乙',
                    left: 600,
                    top: 500,
                    right: 640,
                    bottom: 600,
                },
            ]
        );
    }

    #[test]
    fn vertical_line_with_trustworthy_symbol_boxes_keeps_them() {
        let raw = RawLine {
            vertical: true,
            line_box: Some((200, 100, 240, 340)),
            start: LineStart::Continues,
            symbols: vec![
                raw_symbol("直書", Some((202, 100, 238, 220)), true),
                raw_symbol("字", Some((204, 260, 236, 340)), true),
            ],
        };
        let line = layout_line(&raw, (1000, 1000));
        assert_eq!(
            line,
            vec![
                OcrChar {
                    ch: '直',
                    left: 202,
                    top: 100,
                    right: 238,
                    bottom: 160,
                },
                OcrChar {
                    ch: '書',
                    left: 202,
                    top: 160,
                    right: 238,
                    bottom: 220,
                },
                OcrChar {
                    ch: '字',
                    left: 204,
                    top: 260,
                    right: 236,
                    bottom: 340,
                },
            ]
        );
    }

    #[test]
    fn vertical_line_with_degenerate_boxes_is_dropped() {
        let broken_symbols = vec![
            raw_symbol("禁", Some((0, 1536, 0, 1576)), true),
            raw_symbol("止", Some((0, 1535, 0, 1576)), false),
        ];
        for line_box in [
            None,
            Some((0, 461, 0, 1034)),       // zero width
            Some((624, 461, 665, 461)),    // zero height
            Some((1690, 461, 1750, 1034)), // outside image width
            Some((-10, 461, 30, 1034)),    // negative x
        ] {
            let raw = RawLine {
                vertical: true,
                line_box,
                start: LineStart::Continues,
                symbols: broken_symbols.clone(),
            };
            assert!(
                layout_line(&raw, (1700, 2200)).is_empty(),
                "expected drop for line_box={line_box:?}"
            );
        }
    }

    #[test]
    fn horizontal_line_keeps_symbol_boxes_and_word_spaces_unchanged() {
        let raw = RawLine {
            vertical: false,
            line_box: None,
            start: LineStart::Continues,
            symbols: vec![
                raw_symbol("fi", Some((10, 20, 30, 40)), true),
                raw_symbol("t", Some((30, 20, 40, 40)), false),
                raw_symbol("a", Some((55, 20, 65, 40)), true),
                raw_symbol("隱", Some((70, 20, 90, 40)), true),
                raw_symbol("私", Some((92, 20, 112, 40)), true),
            ],
        };
        let line = layout_line(&raw, (500, 500));
        assert_eq!(
            line,
            vec![
                OcrChar {
                    ch: 'f',
                    left: 10,
                    top: 20,
                    right: 20,
                    bottom: 40,
                },
                OcrChar {
                    ch: 'i',
                    left: 20,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                OcrChar {
                    ch: 't',
                    left: 30,
                    top: 20,
                    right: 40,
                    bottom: 40,
                },
                OcrChar {
                    ch: ' ',
                    left: 40,
                    top: 20,
                    right: 55,
                    bottom: 40,
                },
                OcrChar {
                    ch: 'a',
                    left: 55,
                    top: 20,
                    right: 65,
                    bottom: 40,
                },
                OcrChar {
                    ch: ' ',
                    left: 65,
                    top: 20,
                    right: 70,
                    bottom: 40,
                },
                OcrChar {
                    ch: '隱',
                    left: 70,
                    top: 20,
                    right: 90,
                    bottom: 40,
                },
                OcrChar {
                    ch: '私',
                    left: 92,
                    top: 20,
                    right: 112,
                    bottom: 40,
                },
            ]
        );
    }

    #[test]
    fn empty_lines_produce_no_characters() {
        for vertical in [false, true] {
            let empty = RawLine {
                vertical,
                line_box: Some((10, 10, 50, 200)),
                start: LineStart::Continues,
                symbols: Vec::new(),
            };
            assert!(layout_line(&empty, (500, 500)).is_empty());

            let empty_text = RawLine {
                vertical,
                line_box: Some((10, 10, 50, 200)),
                start: LineStart::Continues,
                symbols: vec![raw_symbol("", Some((10, 10, 50, 50)), true)],
            };
            assert!(layout_line(&empty_text, (500, 500)).is_empty());
        }
    }

    /// A line left out (nothing in it) hands where it began to the next line kept, the larger of
    /// the two starts winning; a line kept takes nothing further on (ADR 0040, #855).
    #[test]
    fn a_line_left_out_hands_where_it_began_to_the_next_line_kept() {
        use LineStart::{Block, Continues, Paragraph};
        let line = |ch| {
            vec![OcrChar {
                ch,
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            }]
        };
        let mut recognition = Recognition::default();
        let mut carried = Continues;
        recognition.push(line('a'), Block, &mut carried);
        recognition.push(Vec::new(), Paragraph, &mut carried);
        recognition.push(line('b'), Continues, &mut carried);
        recognition.push(line('c'), Continues, &mut carried);
        recognition.push(Vec::new(), Block, &mut carried);
        recognition.push(Vec::new(), Paragraph, &mut carried);
        recognition.push(line('d'), Continues, &mut carried);
        recognition.push(Vec::new(), Paragraph, &mut carried);
        recognition.push(line('e'), Block, &mut carried);
        recognition.push(Vec::new(), Paragraph, &mut carried);
        let kept: String = recognition.lines.iter().map(|line| line[0].ch).collect();
        assert_eq!(kept, "abcde");
        assert_eq!(
            recognition.starts,
            [Block, Paragraph, Continues, Block, Block]
        );
        // A start left at the end has no line to go to.
        assert_eq!(carried, Paragraph);
    }
}
