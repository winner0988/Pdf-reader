//! Exporting pages as text, Markdown, PNG or JPEG files (B2-04, #111, ADR 0040, docs/architecture/export.md). The
//! WebView only says what to export. The main process asks the user where, in the system's
//! dialogs (`file_dialog`), gets each page's text or image file from the document's worker, and
//! writes the files; no file content passes through the WebView.
//!
//! Pages are fetched as background work on the render thread, as search does, so the view keeps
//! up during a long export.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ipc_contract::file_names::title_in_file_name;
use ipc_contract::limits::{MAX_SPLIT_FILES, MAX_SPLIT_TITLE_BYTES};
use ipc_contract::types::{
    AnnotationSummary, CompareTextResult, DocumentId, ErrorCode, ExportDone, ExportEvent, IpcError,
    LinkTarget, OutlineResult, PageText, RequestId, TabId,
};
use ipc_contract::worker::{OcrPageState, PageBlock, PageBlockSource};
use tauri::async_runtime::block_on;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};

use crate::documents::Documents;
use crate::ocr::{ExportLink, ExportWait, ExportWaitTimes, Ocr};
use crate::render::Renderer;
use crate::settings::SettingsStore;

/// Exports in progress, so `cancel` can stop them.
#[derive(Default)]
pub struct Exports {
    running: Mutex<HashMap<RequestId, Arc<AtomicBool>>>,
}

impl Exports {
    /// Stops the export `request` before its next page. Unknown requests are ignored.
    pub fn cancel(&self, request: RequestId) {
        if let Some(flag) = self.lock().get(&request) {
            flag.store(true, Ordering::SeqCst);
        }
    }

    fn start(&self, request: RequestId) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.lock().insert(request, flag.clone());
        flag
    }

    fn finish(&self, request: RequestId) {
        self.lock().remove(&request);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RequestId, Arc<AtomicBool>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn cancelled() -> IpcError {
    IpcError {
        code: ErrorCode::Cancelled,
        message: "cancelled".to_owned(),
    }
}

fn not_written(error: io::Error) -> IpcError {
    IpcError {
        code: ErrorCode::Unreadable,
        message: format!("the file could not be written ({:?})", error.kind()),
    }
}

/// Writes `file` whole: the content goes to a new temporary file next to it, which then takes its
/// place, so an interrupted export never leaves half a file under the real name.
fn write_whole(file: &Path, content: &[u8]) -> io::Result<()> {
    let (temporary, mut writer) = new_temporary_file(file)?;
    let written = writer.write_all(content);
    drop(writer);
    let written = written.and_then(|()| fs::rename(&temporary, file));
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// Creates the file to write `file` through: `<file>.tmp`, or `<file>.<n>.tmp` if that name is
/// taken. It is always a new file, so no other file in the user's folder is overwritten.
fn new_temporary_file(file: &Path) -> io::Result<(PathBuf, fs::File)> {
    for attempt in 0..100 {
        let mut name = file.as_os_str().to_owned();
        if attempt > 0 {
            name.push(format!(".{attempt}"));
        }
        name.push(".tmp");
        let temporary = PathBuf::from(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
        {
            Ok(writer) => return Ok((temporary, writer)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

/// What exported file names start with: the document's file name without `.pdf`, made into
/// something Windows takes as the start of a file name (#264). The document may come from another
/// system's files (a share, a folder from a Linux machine) and have characters in its name that a
/// Windows file cannot: those become `_`. Windows also drops a space or a period at the end of a
/// name, and reads a device name (`CON`, `NUL`, `COM1`, ...) as the device whatever follows it, an
/// extension too: those get an underscore after the name.
pub fn stem(display_name: &str) -> String {
    let stem = match display_name.len().checked_sub(4) {
        Some(at)
            if display_name.is_char_boundary(at)
                && display_name[at..].eq_ignore_ascii_case(".pdf") =>
        {
            &display_name[..at]
        }
        _ => display_name,
    };
    let allowed: String = stem
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let allowed = allowed.trim_end_matches([' ', '.']);
    if allowed.trim().is_empty() {
        return "PDF".to_owned();
    }
    // The device name is what comes before the first period (and the spaces before it).
    let (name, extension) = allowed
        .split_once('.')
        .map_or((allowed, None), |(name, rest)| (name, Some(rest)));
    if is_device_name(name) {
        match extension {
            Some(rest) => format!("{name}_.{rest}"),
            None => format!("{name}_"),
        }
    } else {
        allowed.to_owned()
    }
}

/// Whether Windows takes `name` (without any extension) for a device and not a file.
fn is_device_name(name: &str) -> bool {
    let upper = name.trim_end().to_uppercase();
    if matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    upper
        .strip_prefix("COM")
        .or_else(|| upper.strip_prefix("LPT"))
        .is_some_and(|number| {
            let mut chars = number.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('1'..='9' | '¹' | '²' | '³'), None)
            )
        })
}

/// The image file an export writes for each page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageKind {
    /// B2-04.
    Png,
    /// #111.
    Jpeg,
}

impl ImageKind {
    fn extension(self) -> &'static str {
        match self {
            ImageKind::Png => "png",
            ImageKind::Jpeg => "jpg",
        }
    }
}

/// Where each exported page image goes: `<stem>-p<page number>.png` (or `.jpg`) in `folder`.
pub fn image_targets(folder: &Path, stem: &str, pages: &[u32], kind: ImageKind) -> Vec<PathBuf> {
    pages
        .iter()
        .map(|page| folder.join(format!("{stem}-p{}.{}", page + 1, kind.extension())))
        .collect()
}

/// The exported text: each page's lines, then a form feed, as `pdftotext` does. A page without
/// text says so instead of being silently empty.
pub fn text_file(pages: &[PageText], strings: &crate::strings::Strings) -> String {
    let mut text = String::new();
    for page in pages {
        if page.lines.is_empty() {
            text.push_str(strings.no_text_layer_page);
            text.push_str("\r\n");
        }
        for line in &page.lines {
            text.push_str(&line.text);
            text.push_str("\r\n");
        }
        text.push('\u{c}');
    }
    text
}

/// Runs `work` on each page in turn as background work on the render thread, sending progress,
/// until done or cancelled. Blocks: call it on the blocking pool.
fn each_page<T: Send + 'static>(
    app: &AppHandle,
    request: RequestId,
    pages: &[u32],
    channel: &Channel<ExportEvent>,
    work: impl Fn(&AppHandle, u32) -> Result<T, IpcError> + Send + Sync + Clone + 'static,
    done: impl FnMut(u32, T) -> Result<(), IpcError>,
) -> Result<(), IpcError> {
    each_page_prepared(app, request, pages, channel, |_, _, _| Ok(()), work, done)
}

/// As [`each_page`], with `prepare` run first for each page here, on the blocking pool and not on
/// the render thread, since it may wait (a Markdown export has the page recognised first, ADR
/// 0040): it is given the flag that `cancel` sets.
fn each_page_prepared<T: Send + 'static>(
    app: &AppHandle,
    request: RequestId,
    pages: &[u32],
    channel: &Channel<ExportEvent>,
    mut prepare: impl FnMut(&AppHandle, u32, &AtomicBool) -> Result<(), IpcError>,
    work: impl Fn(&AppHandle, u32) -> Result<T, IpcError> + Send + Sync + Clone + 'static,
    mut done: impl FnMut(u32, T) -> Result<(), IpcError>,
) -> Result<(), IpcError> {
    let exports = app.state::<Exports>();
    let stop = exports.start(request);
    let total = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let result = (|| {
        for (index, page) in pages.iter().copied().enumerate() {
            if stop.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            prepare(app, page, &stop)?;
            if stop.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            let (handle, work) = (app.clone(), work.clone());
            let value = block_on(
                app.state::<Renderer>()
                    .in_background(move || work(&handle, page)),
            )
            .ok_or_else(cancelled)??;
            done(page, value)?;
            let pages_done = u32::try_from(index + 1).unwrap_or(u32::MAX);
            // Nobody listening any more is no reason to stop writing.
            let _ = channel.send(ExportEvent::Progress { pages_done, total });
        }
        Ok(())
    })();
    exports.finish(request);
    result
}

/// A file of a split document (B2-06): where it goes, and which pages of the document it takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitFile {
    pub path: PathBuf,
    pub pages: Vec<u32>,
}

/// The files `pages` are split into when each takes `count` of them at most, in `folder`: named
/// by the pages they take, or by their number when those do not follow one another.
pub fn split_targets(
    folder: &Path,
    stem: &str,
    pages: &[u32],
    count: usize,
    strings: &crate::strings::Strings,
) -> Vec<SplitFile> {
    let chunks: Vec<&[u32]> = pages.chunks(count.max(1)).collect();
    chunks
        .iter()
        .enumerate()
        .map(|(part, chunk)| SplitFile {
            path: folder.join(strings.split_part_name(stem, chunk, part, chunks.len())),
            pages: chunk.to_vec(),
        })
        .collect()
}

/// Writes each of `files` of `doc` in turn, as background work on the render thread, sending
/// progress (in pages) until done or cancelled. Files written before a cancel or a failure stay.
/// Blocks: call it on the blocking pool.
pub fn write_pdfs(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    files: &[SplitFile],
    channel: &Channel<ExportEvent>,
) -> Result<(), IpcError> {
    let exports = app.state::<Exports>();
    let stop = exports.start(request);
    let total = files.iter().fold(0u32, |sum, file| {
        sum.saturating_add(u32::try_from(file.pages.len()).unwrap_or(u32::MAX))
    });
    let result = (|| {
        let mut pages_done = 0u32;
        for file in files {
            if stop.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            let (handle, file) = (app.clone(), file.clone());
            block_on(app.state::<Renderer>().in_background(move || {
                handle
                    .state::<Documents>()
                    .save_pages(doc, &file.pages, &file.path)
                    .map(|()| file.pages.len())
            }))
            .ok_or_else(cancelled)?
            .map(|written| {
                pages_done = pages_done.saturating_add(u32::try_from(written).unwrap_or(u32::MAX));
            })?;
            // Nobody listening any more is no reason to stop writing.
            let _ = channel.send(ExportEvent::Progress { pages_done, total });
        }
        Ok(())
    })();
    exports.finish(request);
    result
}

/// A part of a document split by its bookmarks (B11-01).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkPart {
    /// The title of the bookmark that starts it: untrusted text. `None` for the pages before the
    /// first bookmark.
    pub title: Option<String>,
    pub pages: Vec<u32>,
}

/// The parts the bookmarks of a document of `page_count` pages split it into (B11-01): each
/// top-level bookmark that goes to a page starts one there, which ends before the next. Parts are
/// in the order of the pages, whatever the order of the bookmarks; of several bookmarks that go to
/// the same page, the first in the outline names the part. The pages before the first bookmark are
/// a part too, so that every page is in exactly one. Empty when no bookmark can start a part.
pub fn bookmark_parts(outline: &OutlineResult, page_count: u32) -> Vec<BookmarkPart> {
    let mut starts: BTreeMap<u32, &str> = BTreeMap::new();
    for item in outline.items.iter().filter(|item| item.depth == 0) {
        if let Some(LinkTarget::Page { page_index, .. }) = item.target
            && page_index < page_count
        {
            starts.entry(page_index).or_insert(&item.title);
        }
    }
    let Some(&first) = starts.keys().next() else {
        return Vec::new();
    };
    let mut parts = Vec::with_capacity(starts.len() + 1);
    if first > 0 {
        parts.push(BookmarkPart {
            title: None,
            pages: (0..first).collect(),
        });
    }
    let ends = starts.keys().copied().skip(1).chain([page_count]);
    for ((&start, &title), end) in starts.iter().zip(ends) {
        parts.push(BookmarkPart {
            title: Some(title.to_owned()),
            pages: (start..end).collect(),
        });
    }
    parts
}

/// The parts to write of a document split by its bookmarks (B11-01), or why it cannot be: more
/// bookmarks than are read, so that some would be missed in silence; none that goes to a page; or
/// more files than one split makes.
pub fn parts_to_write(
    outline: &OutlineResult,
    page_count: u32,
) -> Result<Vec<BookmarkPart>, IpcError> {
    let refused = |code, message: &str| {
        Err(IpcError {
            code,
            message: message.to_owned(),
        })
    };
    if outline.truncated {
        return refused(
            ErrorCode::LimitExceeded,
            "the document has more bookmarks than are read",
        );
    }
    let parts = bookmark_parts(outline, page_count);
    if parts.is_empty() {
        return refused(
            ErrorCode::InvalidArgument,
            "no top-level bookmark goes to a page",
        );
    }
    if parts.len() > MAX_SPLIT_FILES as usize {
        return refused(
            ErrorCode::TooManyFiles,
            "the split would make too many files",
        );
    }
    Ok(parts)
}

/// Where the parts of a document split by its bookmarks go, in `folder`: named by the number of
/// the part and the bookmark's title, made into something that can only be a file name. The number
/// also keeps parts with the same title apart. A part without a title is named by its pages.
pub fn bookmark_targets(
    folder: &Path,
    stem: &str,
    parts: Vec<BookmarkPart>,
    strings: &crate::strings::Strings,
) -> Vec<SplitFile> {
    let width = parts.len().to_string().len();
    parts
        .into_iter()
        .enumerate()
        .map(|(index, part)| {
            let title = title_in_file_name(
                part.title.as_deref().unwrap_or_default(),
                MAX_SPLIT_TITLE_BYTES,
            );
            let name = if title.is_empty() {
                strings.split_file_name(stem, &part.pages)
            } else {
                format!("{title}.pdf")
            };
            SplitFile {
                path: folder.join(format!("{:0width$}-{name}", index + 1)),
                pages: part.pages,
            }
        })
        .collect()
}

/// `name` as Windows compares file names: letter by letter, without what a letter becomes only at
/// the end of a word (`to_lowercase` of a Greek sigma) or as two letters.
fn without_case(name: &str) -> String {
    fn single(mut letters: impl Iterator<Item = char>) -> Option<char> {
        letters.next().filter(|_| letters.next().is_none())
    }
    name.chars()
        .map(|letter| {
            // Greek letters with an iota below them have one lower case letter and no upper case one.
            single(letter.to_uppercase())
                .or_else(|| single(letter.to_lowercase()))
                .unwrap_or(letter)
        })
        .collect()
}

/// The files in `folder` with a name that a split by size of a document of `page_count` pages may
/// write (B11-01): `<stem>-p<page>.pdf` or `<stem>-p<first>-<last>.pdf`, in any case, as Windows
/// compares names. Which pages go together is only known once they are written, so the user is
/// asked about all of these first.
pub fn files_a_split_by_size_may_replace(
    folder: &Path,
    stem: &str,
    page_count: u32,
) -> Result<Vec<PathBuf>, IpcError> {
    let prefix = without_case(&format!("{stem}-p"));
    // A page's number as it is written: no sign, no leading zero.
    let number = |text: &str| -> Option<u32> {
        let number = text.parse().ok()?;
        ((1..=page_count).contains(&number) && number.to_string() == text).then_some(number)
    };
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).map_err(not_written)? {
        let entry = entry.map_err(not_written)?;
        let name = without_case(&entry.file_name().to_string_lossy());
        let Some(pages) = name
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(".PDF"))
        else {
            continue;
        };
        let taken = match pages.split_once('-') {
            None => number(pages).is_some(),
            Some((first, last)) => {
                matches!((number(first), number(last)), (Some(first), Some(last)) if first < last)
            }
        };
        if taken {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// How many trial writes of a file split by size go where the sizes measured so far point, before
/// each one halves what is left to try (B11-01, docs/architecture/split.md).
const ESTIMATED_TRIALS: u32 = 4;

/// Finds how many of the `left` pages that follow go into one file of at most `max_bytes` (B11-01):
/// `trial(count)` writes the first `count` of them and gives the size of the file and the file. The
/// answer is the largest count that fits, as long as more pages never make a smaller file, and the
/// file that trial wrote: it is measured, never estimated. A first page that does not fit is
/// alone, whatever its size. `first` is the count to try first.
///
/// The first trials follow the sizes measured, which is nearly always enough: pages of about the
/// same size take two or three. The rest halve what is left, so there are never more than
/// [`ESTIMATED_TRIALS`] and the binary logarithm of the pages left, rounded up. Every file but
/// the best so far is dropped at once.
fn fill_file<T>(
    left: u32,
    max_bytes: u64,
    first: u32,
    mut trial: impl FnMut(u32) -> Result<(u64, T), IpcError>,
) -> Result<(u32, u64, T), IpcError> {
    // `fits` pages fit; `over` do not, or are more than there are.
    let (mut fits, mut fits_bytes) = (0u32, 0u64);
    let (mut over, mut over_bytes) = (left.saturating_add(1), None::<u64>);
    let mut best = None;
    let mut trials = 0;
    let mut count = first.clamp(1, left.max(1));
    loop {
        let (bytes, file) = trial(count)?;
        trials += 1;
        if bytes <= max_bytes {
            (fits, fits_bytes) = (count, bytes);
            best = Some((count, bytes, file));
        } else {
            (over, over_bytes) = (count, Some(bytes));
            if count == 1 {
                return Ok((1, bytes, file));
            }
        }
        if over - fits <= 1
            && let Some(best) = best.take()
        {
            return Ok(best);
        }
        count = if trials < ESTIMATED_TRIALS {
            // How much each page adds: between the two sizes measured, or on average so far.
            let (pages, added) = match over_bytes {
                Some(over_bytes) => (over - fits, over_bytes - fits_bytes),
                None => (fits, fits_bytes),
            };
            let room = u128::from(max_bytes - fits_bytes);
            let more = room * u128::from(pages) / u128::from(added.max(1));
            fits.saturating_add(u32::try_from(more).unwrap_or(u32::MAX))
        } else {
            fits + (over - fits) / 2
        }
        .clamp(fits + 1, over - 1);
    }
}

/// Splits a document of `page_count` pages into files of at most `max_bytes` each, one after the
/// other (B11-01): `trial` writes some pages to a file that has no name of its own yet and gives
/// its size, and `place` gives the one that is kept its name. Stops at the first error; the files
/// placed before it stay. So do they when there would be more than `MAX_SPLIT_FILES`, which is
/// only known by then.
pub fn split_by_size<T>(
    page_count: u32,
    max_bytes: u64,
    mut trial: impl FnMut(&[u32]) -> Result<(u64, T), IpcError>,
    mut place: impl FnMut(T, u32) -> Result<(), IpcError>,
) -> Result<ExportDone, IpcError> {
    let mut done = ExportDone::default();
    let mut start = 0;
    // The whole document first: it may fit, and says how large its pages are.
    let mut first = page_count;
    while start < page_count {
        if done.split_files == MAX_SPLIT_FILES {
            return Err(IpcError {
                code: ErrorCode::TooManyFiles,
                message: "the split would make too many files".to_owned(),
            });
        }
        let (count, bytes, file) = fill_file(page_count - start, max_bytes, first, |count| {
            trial(&(start..start + count).collect::<Vec<u32>>())
        })?;
        start += count;
        place(file, start)?;
        done.split_files += 1;
        if bytes > max_bytes {
            done.split_files_over_size += 1;
        }
        // The next pages are likely much like these.
        first = count;
    }
    Ok(done)
}

/// Splits the whole of `doc`, `page_count` pages, into files of at most `max_bytes` each in
/// `folder` (B11-01), named by their pages. As [`write_pdfs`]: background work on the render
/// thread, with progress in pages, and files written before a cancel or a failure stay. A cancel
/// takes effect before the next trial write. Blocks: call it on the blocking pool.
#[allow(clippy::too_many_arguments)]
pub fn write_pdfs_by_size(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    page_count: u32,
    max_bytes: u32,
    folder: &Path,
    stem: &str,
    channel: &Channel<ExportEvent>,
) -> Result<ExportDone, IpcError> {
    let strings = *app.state::<&'static crate::strings::Strings>();
    let exports = app.state::<Exports>();
    let stop = exports.start(request);
    let progress = |pages_done| {
        // Nobody listening any more is no reason to stop writing.
        let _ = channel.send(ExportEvent::Progress {
            pages_done,
            total: page_count,
        });
    };
    progress(0);
    let result = split_by_size(
        page_count,
        u64::from(max_bytes),
        |pages| {
            if stop.load(Ordering::SeqCst) {
                return Err(cancelled());
            }
            let destination = folder.join(strings.split_file_name(stem, pages));
            let (handle, pages) = (app.clone(), pages.to_vec());
            let file = block_on(app.state::<Renderer>().in_background(move || {
                handle
                    .state::<Documents>()
                    .pages_file(doc, &pages, &destination)
            }))
            .ok_or_else(cancelled)??;
            Ok((file.bytes(), file))
        },
        |file, pages_done| {
            file.place()?;
            progress(pages_done);
            Ok(())
        },
    );
    exports.finish(request);
    result
}

/// Writes `pages` of `doc` to `file` as a Word document (B3-02): one request to the document's
/// worker, as background work on the render thread, with progress at the start and the end (the
/// worker says nothing between). Nothing is written if it is cancelled before it starts, and what
/// the worker is making cannot be stopped: the file is replaced only when it is done.
/// Blocks: call it on the blocking pool.
pub fn write_docx(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    pages: &[u32],
    keep_layout: bool,
    file: &Path,
    channel: &Channel<ExportEvent>,
) -> Result<(), IpcError> {
    let exports = app.state::<Exports>();
    let stop = exports.start(request);
    let total = u32::try_from(pages.len()).unwrap_or(u32::MAX);
    let result = (|| {
        if stop.load(Ordering::SeqCst) {
            return Err(cancelled());
        }
        let _ = channel.send(ExportEvent::Progress {
            pages_done: 0,
            total,
        });
        let (handle, pages, file) = (app.clone(), pages.to_vec(), file.to_path_buf());
        block_on(app.state::<Renderer>().in_background(move || {
            handle
                .state::<Documents>()
                .docx_export(doc, &pages, keep_layout, &file)
        }))
        .ok_or_else(cancelled)??;
        let _ = channel.send(ExportEvent::Progress {
            pages_done: total,
            total,
        });
        Ok(())
    })();
    exports.finish(request);
    result
}

/// Writes the text of `pages` of `doc` to `file`, whole: nothing is written if it is cancelled.
pub fn write_text(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    pages: &[u32],
    file: &Path,
    channel: &Channel<ExportEvent>,
) -> Result<(), IpcError> {
    let mut texts = Vec::with_capacity(pages.len());
    each_page(
        app,
        request,
        pages,
        channel,
        move |app, page| app.state::<Documents>().page_text(doc, page),
        |_, text| {
            texts.push(text);
            Ok(())
        },
    )?;
    let strings = *app.state::<&'static crate::strings::Strings>();
    write_whole(file, text_file(&texts, strings).as_bytes()).map_err(not_written)
}

/// Writes `pages` of `doc` as one Markdown file (ADR 0040, #855), whole: nothing is written if it
/// is cancelled. The worker finds each page's blocks; the file is made here
/// (`crate::markdown`), so no text of the document passes through the WebView.
///
/// With `recognise`, each page that is a scan not recognised yet is recognised before its blocks
/// are asked for ([`crate::ocr::recognise_for_export`]), in the language the OCR settings choose,
/// whatever they say about recognising on its own: the user asked for it. Once there is no
/// language, or the worker stops answering for pages, the remaining pages are not waited for.
/// Without it, a scan is written as one with nothing recognised, even if the tab's OCR read it.
/// Gives how many pages are scans with nothing recognised.
#[allow(clippy::too_many_arguments)]
pub fn write_markdown(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    pages: &[u32],
    recognise: bool,
    file: &Path,
    channel: &Channel<ExportEvent>,
) -> Result<u32, IpcError> {
    let mut found = Vec::with_capacity(pages.len());
    let mut recognising = recognise;
    let language = app.state::<SettingsStore>().get().ocr_language;
    let tab = app.state::<Documents>().tab_of(doc);
    // While it may recognise, the export is one of the documents being read (at most two).
    let _turn = match (recognise, tab) {
        (true, Some(tab)) => Some(app.state::<Arc<Ocr>>().begin_export(tab)),
        _ => None,
    };
    each_page_prepared(
        app,
        request,
        pages,
        channel,
        |app, page, stop| {
            if !recognising {
                return Ok(());
            }
            let ocr = app.state::<Arc<Ocr>>();
            let documents = app.state::<Documents>();
            let mut link = ExportOcrLink::new(&documents, &ocr, doc, tab);
            let waited = crate::ocr::recognise_for_export(
                &mut link,
                ocr.languages(),
                language.as_deref(),
                page,
                stop,
                ExportWaitTimes::default(),
            )?;
            if waited != ExportWait::Settled {
                recognising = false;
            }
            Ok(())
        },
        move |app, page| app.state::<Documents>().page_blocks(doc, page),
        |page, (source, blocks, truncated)| {
            found.push(markdown_page(page, source, blocks, truncated, recognise));
            Ok(())
        },
    )?;
    let strings = *app.state::<&'static crate::strings::Strings>();
    write_whole(
        file,
        crate::markdown::markdown_file(&found, strings).as_bytes(),
    )
    .map_err(not_written)?;
    let scans = found
        .iter()
        .filter(|page| page.is_unrecognised_scan())
        .count();
    Ok(u32::try_from(scans).unwrap_or(u32::MAX))
}

/// A page of a Markdown export as the worker found it. Without `recognise`, what OCR read in a
/// scan is not written: the scan is one with nothing recognised (ADR 0040, "掃描頁").
fn markdown_page(
    page: u32,
    source: PageBlockSource,
    blocks: Vec<PageBlock>,
    truncated: bool,
    recognise: bool,
) -> crate::markdown::MarkdownPage {
    let number = page + 1;
    if source == PageBlockSource::Recognised && !recognise {
        return crate::markdown::MarkdownPage {
            number,
            source: PageBlockSource::Scan,
            blocks: Vec::new(),
            truncated: false,
        };
    }
    crate::markdown::MarkdownPage {
        number,
        source,
        blocks,
        truncated,
    }
}

/// A Markdown export's way to its document's worker for recognising (ADR 0040, #855): each
/// request holds the document only while it lasts, and what a poll takes goes to the tab's OCR
/// session, which tells the page as it always does.
pub(crate) struct ExportOcrLink<'a> {
    documents: &'a Documents,
    ocr: &'a Ocr,
    doc: DocumentId,
    tab: Option<TabId>,
    /// How many pages the worker had reported finished at the last poll, whoever polled them.
    seen: Option<u64>,
}

impl<'a> ExportOcrLink<'a> {
    /// A link for one page of an export of `doc`, shown in `tab` if it is open in one.
    pub(crate) fn new(
        documents: &'a Documents,
        ocr: &'a Ocr,
        doc: DocumentId,
        tab: Option<TabId>,
    ) -> Self {
        Self {
            documents,
            ocr,
            doc,
            tab,
            seen: None,
        }
    }
}

impl ExportLink for ExportOcrLink<'_> {
    fn check_page(&mut self, page_index: u32) -> Result<OcrPageState, IpcError> {
        self.documents
            .with_ocr_link(self.doc, |link| link.check_page(page_index))
    }

    fn load_language(&mut self, language: &str, data: Vec<u8>) -> Result<(), IpcError> {
        self.documents
            .with_ocr_link(self.doc, |link| link.load_language(language, data))
    }

    /// Pages the tab's OCR session polled count too: the worker finished them all the same, so
    /// an export does not take a worker that goes on for a stuck one.
    fn poll(&mut self) -> Result<(usize, u32), IpcError> {
        let before = match self.seen {
            Some(seen) => seen,
            None => self.documents.ocr_pages_finished(self.doc)?,
        };
        let (finished, waiting) = self.documents.with_ocr_link(self.doc, |link| link.poll())?;
        if let Some(tab) = self.tab {
            self.ocr.deliver(tab, finished);
        }
        let now = self.documents.ocr_pages_finished(self.doc)?;
        self.seen = Some(now);
        let count = usize::try_from(now.saturating_sub(before)).unwrap_or(usize::MAX);
        Ok((count, waiting))
    }

    fn has_turn(&mut self) -> bool {
        self.tab.is_none_or(|tab| self.ocr.export_may_read(tab))
    }
}

/// A summary of annotations (B3-18) as a file: plain text with the page and kind on each line,
/// or Markdown with a heading for each page and a list item for each annotation; first the
/// document's `name`, if given, and last a note if the summary stopped before the end. A drawing,
/// a stamp, or a mark that covers no text is listed by its kind alone. Lines end in `\n`.
pub fn annotation_summary_file(
    summary: &AnnotationSummary,
    markdown: bool,
    name: Option<&str>,
    strings: &crate::strings::Strings,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(name) = name {
        lines.push(if markdown {
            format!("# {}", escape_markdown(name))
        } else {
            name.to_owned()
        });
    }
    let mut page = None;
    for item in &summary.items {
        if page != Some(item.page_index) {
            page = Some(item.page_index);
            if !lines.is_empty() {
                lines.push(String::new());
            }
            if markdown {
                lines.push(format!(
                    "## {}",
                    strings.annotation_summary_page(item.page_index + 1)
                ));
                lines.push(String::new());
            }
        }
        let kind = strings.annotation_kind_name(item.kind);
        let mut text = item.text.split('\n');
        let first = text.next().filter(|line| !line.is_empty());
        if markdown {
            let mut entry = match first {
                Some(first) => format!(
                    "- **{kind}**{}{}",
                    strings.annotation_summary_colon,
                    escape_markdown(first)
                ),
                None => format!("- **{kind}**"),
            };
            // The lines of a note stay lines (a hard break), in the same list item; an empty
            // one would end the item.
            for line in text.filter(|line| !line.is_empty()) {
                entry.push_str("\\\n  ");
                entry.push_str(&escape_markdown(line));
            }
            lines.push(entry);
        } else {
            let page = strings.annotation_summary_page(item.page_index + 1);
            lines.push(match first {
                Some(first) => format!(
                    "{page}{}{kind}{}{first}",
                    strings.annotation_summary_pipe, strings.annotation_summary_colon
                ),
                None => format!("{page}{}{kind}", strings.annotation_summary_pipe),
            });
            lines.extend(text.map(|line| {
                if line.is_empty() {
                    String::new()
                } else {
                    format!("  {line}")
                }
            }));
        }
    }
    if summary.truncated {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(strings.annotation_summary_truncated.to_owned());
    }
    let mut file = lines.join("\n");
    file.push('\n');
    file
}

/// `text` (one line) as Markdown that reads as the text itself: each character Markdown gives a
/// meaning to is escaped, and so is what would start a list, a heading or a quote at the start
/// of a line.
fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '|' | '~' | '#' | '&'
        ) {
            out.push('\\');
        }
        out.push(c);
    }
    let digits = out.chars().take_while(char::is_ascii_digit).count();
    if out.starts_with(['-', '+', '=']) {
        out.insert(0, '\\');
    } else if digits > 0 && out[digits..].starts_with(['.', ')']) {
        out.insert(digits, '\\');
    }
    out
}

/// Writes the annotation summary `content` (B3-18) to `file`, whole, with Windows line ends as
/// the text export has.
pub fn write_annotation_summary(file: &Path, content: &str) -> Result<(), IpcError> {
    let content = content.replace("\r\n", "\n").replace('\n', "\r\n");
    write_whole(file, content.as_bytes()).map_err(not_written)
}

/// Writes the XFDF document `content` (#446) to `file`, whole, UTF-8 without BOM.
pub fn write_xfdf(file: &Path, content: &str) -> Result<(), IpcError> {
    write_whole(file, content.as_bytes()).map_err(not_written)
}

/// Writes exported form data bytes (FDF, XFDF, XML, or CSV, B9-05, #905, ADR 0042) to `file`,
/// atomically via a sibling temporary file and rename.
pub fn write_form_data(file: &Path, content: &[u8]) -> Result<(), IpcError> {
    write_whole(file, content).map_err(not_written)
}

/// Formats a text comparison outcome as Plain text or Markdown (B3-24, E9).
pub fn compare_text_file(
    result: &CompareTextResult,
    markdown: bool,
    name_a: &str,
    name_b: &str,
    strings: &crate::strings::Strings,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let title = strings.compare_title(name_a, name_b);

    if markdown {
        lines.push(format!("# {}", escape_markdown(&title)));
        lines.push(String::new());
    } else {
        lines.push(title);
        lines.push(String::new());
    }

    if result.identical {
        lines.push(strings.compare_identical.to_owned());
    } else if result.empty {
        lines.push(strings.compare_empty.to_owned());
    } else {
        if result.empty_a && !result.empty_b {
            lines.push(strings.compare_no_text_one_side(name_a));
            lines.push(String::new());
        } else if !result.empty_a && result.empty_b {
            lines.push(strings.compare_no_text_one_side(name_b));
            lines.push(String::new());
        }

        let del_label = strings.compare_label_deleted;
        let ins_label = strings.compare_label_inserted;
        let colon = strings.compare_colon;

        for (i, item) in result.items.iter().enumerate() {
            let page_a = item.page_a + 1;
            let page_b = item.page_b + 1;
            let header = strings.compare_item_header(page_a, name_a, page_b, name_b);

            if markdown {
                lines.push(format!("## {}. {}", i + 1, escape_markdown(&header)));
                lines.push(String::new());
                if !item.deleted.is_empty() {
                    let del = escape_markdown(&item.deleted);
                    lines.push(format!("- **{del_label}**{colon}~~{del}~~"));
                }
                if !item.inserted.is_empty() {
                    let ins = escape_markdown(&item.inserted);
                    lines.push(format!("- **{ins_label}**{colon}{ins}"));
                }
                lines.push(String::new());
            } else {
                lines.push(format!("{}. {header}", i + 1));
                if !item.deleted.is_empty() {
                    lines.push(format!("  - {del_label}{colon}{}", item.deleted));
                }
                if !item.inserted.is_empty() {
                    lines.push(format!("  + {ins_label}{colon}{}", item.inserted));
                }
                lines.push(String::new());
            }
        }
    }

    if result.truncated {
        lines.push(strings.compare_truncated.to_owned());
    }
    if result.page_text_truncated {
        lines.push(strings.compare_page_text_truncated.to_owned());
    }
    if result.recognised {
        lines.push(strings.compare_recognised_note.to_owned());
    }

    lines.join("\n")
}

/// Writes the text comparison `content` (B3-24, E9) to `file`, whole, with Windows line ends.
pub fn write_compare_text(file: &Path, content: &str) -> Result<(), IpcError> {
    let content = content.replace("\r\n", "\n").replace('\n', "\r\n");
    write_whole(file, content.as_bytes()).map_err(not_written)
}

/// Writes each of `pages` of `doc` as an image file of `kind` at `dpi` to its target. Pages
/// written before a cancel or a failure stay.
#[allow(clippy::too_many_arguments)]
pub fn write_images(
    app: &AppHandle,
    request: RequestId,
    doc: DocumentId,
    pages: &[u32],
    dpi: u32,
    kind: ImageKind,
    targets: &[PathBuf],
    channel: &Channel<ExportEvent>,
) -> Result<(), IpcError> {
    let targets: HashMap<u32, &PathBuf> = pages.iter().copied().zip(targets).collect();
    each_page(
        app,
        request,
        pages,
        channel,
        move |app, page| app.state::<Documents>().render_image(doc, page, dpi, kind),
        |page, image| write_whole(targets[&page], &image).map_err(not_written),
    )
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::{
        AnnotationId, AnnotationSummaryItem, AnnotationSummaryKind, BookmarkId, OutlineItem, Point,
        Quad, Rect, TextLine,
    };

    use super::*;
    use crate::strings;

    #[test]
    fn without_the_option_what_ocr_read_in_a_scan_is_not_written() {
        let block = || PageBlock::Text {
            bounds: Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 10.0,
                y1: 10.0,
            },
            text: "RECOGNISED".to_owned(),
            lines: 1,
            size: 12.0,
            size_chars: 10,
            bold: false,
        };
        let page = markdown_page(2, PageBlockSource::Recognised, vec![block()], true, false);
        assert_eq!(
            (page.number, page.source, page.blocks.len(), page.truncated),
            (3, PageBlockSource::Scan, 0, false)
        );
        let page = markdown_page(2, PageBlockSource::Recognised, vec![block()], true, true);
        assert_eq!(
            (page.source, page.blocks.len(), page.truncated),
            (PageBlockSource::Recognised, 1, true)
        );
        for source in [PageBlockSource::Text, PageBlockSource::Scan] {
            let page = markdown_page(0, source, Vec::new(), false, false);
            assert_eq!(page.source, source);
        }
    }

    #[test]
    fn file_names_come_from_the_document_name() {
        assert_eq!(stem("報告.pdf"), "報告");
        assert_eq!(stem("Report.PDF"), "Report");
        assert_eq!(stem("notes"), "notes");
        assert_eq!(stem(".pdf"), "PDF");
        let targets = image_targets(Path::new(r"C:\out"), "報告", &[0, 9], ImageKind::Png);
        assert_eq!(
            targets,
            [
                PathBuf::from(r"C:\out\報告-p1.png"),
                PathBuf::from(r"C:\out\報告-p10.png")
            ]
        );
        let targets = image_targets(Path::new(r"C:\out"), "報告", &[2], ImageKind::Jpeg);
        assert_eq!(targets, [PathBuf::from(r"C:\out\報告-p3.jpg")]);
    }

    #[test]
    fn what_windows_does_not_allow_in_a_file_name_is_not_in_the_start_of_one() {
        // A document from another system's files (#264).
        assert_eq!(stem("report?final*<1>.pdf"), "report_final__1_");
        assert_eq!(stem("a:b|c\"d/e\\f.pdf"), "a_b_c_d_e_f");
        assert_eq!(stem("tab\there\u{1}.pdf"), "tab_here_");
        assert_eq!(
            stem("報告？.pdf"),
            "報告？",
            "a full-width mark is a different character"
        );
        // A space or a period at the end is dropped by Windows: it never reaches the name.
        assert_eq!(stem("name . .pdf"), "name");
        assert_eq!(stem("name...pdf"), "name");
        assert_eq!(stem("...pdf"), "PDF");
        assert_eq!(stem("???.pdf"), "___");
        assert_eq!(stem("   .pdf"), "PDF");
        // Devices, with or without an extension, in any case.
        for (name, expected) in [
            ("CON.pdf", "CON_"),
            ("nul", "nul_"),
            ("Prn .pdf", "Prn_"),
            ("Com1.pdf", "Com1_"),
            ("LPT9.old.pdf", "LPT9_.old"),
            ("AUX.txt.pdf", "AUX_.txt"),
            ("conin$.pdf", "conin$_"),
            ("COM\u{b2}.pdf", "COM\u{b2}_"),
        ] {
            assert_eq!(stem(name), expected, "{name}");
        }
        // Not devices.
        for name in [
            "COM10.pdf",
            "COM0.pdf",
            "console.pdf",
            "LPT.pdf",
            "xCON.pdf",
            "a.con.pdf",
        ] {
            assert_eq!(stem(name), name.trim_end_matches(".pdf"), "{name}");
        }
        // The names built from it are names Windows takes.
        let bad = stem("a?b*c.pdf");
        let [target] = &image_targets(Path::new(r"C:\out"), &bad, &[0], ImageKind::Png)[..] else {
            panic!("one target")
        };
        assert_eq!(target, &PathBuf::from(r"C:\out\a_b_c-p1.png"));
    }

    #[test]
    fn a_split_makes_files_of_so_many_pages_named_by_them() {
        let zh = &strings::ZH_TW;
        let pages: Vec<u32> = (0..10).collect();
        let files = split_targets(Path::new(r"C:\out"), "報告", &pages, 4, zh);
        let named: Vec<(PathBuf, Vec<u32>)> = files
            .into_iter()
            .map(|file| (file.path, file.pages))
            .collect();
        assert_eq!(
            named,
            [
                (PathBuf::from(r"C:\out\報告-p1-4.pdf"), vec![0, 1, 2, 3]),
                (PathBuf::from(r"C:\out\報告-p5-8.pdf"), vec![4, 5, 6, 7]),
                (PathBuf::from(r"C:\out\報告-p9-10.pdf"), vec![8, 9]),
            ]
        );
        // One page a file; a choice that skips pages is numbered, not named by them.
        let each = split_targets(Path::new(r"C:\out"), "報告", &[0, 1], 1, zh);
        assert_eq!(each[1].path, PathBuf::from(r"C:\out\報告-p2.pdf"));
        let skipping = split_targets(Path::new(r"C:\out"), "報告", &[0, 2, 4, 6], 2, zh);
        assert_eq!(skipping[0].path, PathBuf::from(r"C:\out\報告-1.pdf"));
        assert_eq!(skipping[1].pages, [4, 6]);
    }

    fn bookmark(depth: u16, title: &str, target: Option<LinkTarget>) -> OutlineItem {
        OutlineItem {
            id: BookmarkId(0),
            title: title.to_owned(),
            depth,
            target,
        }
    }

    fn to_page(page_index: u32) -> Option<LinkTarget> {
        Some(LinkTarget::Page {
            page_index,
            x: None,
            y: None,
        })
    }

    fn outline_of(items: Vec<OutlineItem>) -> OutlineResult {
        OutlineResult {
            items,
            truncated: false,
        }
    }

    #[test]
    fn bookmarks_split_a_document_into_parts_that_have_every_page_once() {
        let outline = outline_of(vec![
            // Out of order, nested, two on one page, one past the end, one outside, one nowhere.
            bookmark(0, "Third", to_page(7)),
            bookmark(1, "Inside the third", to_page(8)),
            bookmark(0, "First", to_page(2)),
            bookmark(0, "Also on page 3", to_page(2)),
            bookmark(0, "Past the end", to_page(10)),
            bookmark(
                0,
                "Web",
                Some(LinkTarget::Uri {
                    uri: "https://example.com/".to_owned(),
                }),
            ),
            bookmark(0, "Nowhere", None),
            bookmark(0, "Second", to_page(4)),
        ]);
        let parts = parts_to_write(&outline, 10).unwrap();
        let named: Vec<(Option<&str>, &[u32])> = parts
            .iter()
            .map(|part| (part.title.as_deref(), part.pages.as_slice()))
            .collect();
        assert_eq!(
            named,
            [
                (None, &[0, 1][..]),
                (Some("First"), &[2, 3][..]),
                (Some("Second"), &[4, 5, 6][..]),
                (Some("Third"), &[7, 8, 9][..]),
            ]
        );
        let all: Vec<u32> = parts.iter().flat_map(|part| part.pages.clone()).collect();
        assert_eq!(all, (0..10).collect::<Vec<u32>>());
        // A bookmark on the first page leaves nothing before it.
        let parts = parts_to_write(&outline_of(vec![bookmark(0, "All", to_page(0))]), 3).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].pages, [0, 1, 2]);
    }

    #[test]
    fn a_document_whose_bookmarks_cannot_split_it_is_refused_with_the_reason() {
        let code =
            |outline: &OutlineResult, pages| parts_to_write(outline, pages).unwrap_err().code;
        let useless = outline_of(vec![
            bookmark(0, "Heading", None),
            bookmark(1, "Nested only", to_page(1)),
        ]);
        assert_eq!(code(&useless, 5), ErrorCode::InvalidArgument);
        assert_eq!(code(&outline_of(vec![]), 5), ErrorCode::InvalidArgument);
        let mut cut = outline_of(vec![bookmark(0, "One", to_page(0))]);
        cut.truncated = true;
        assert_eq!(code(&cut, 5), ErrorCode::LimitExceeded);
        let each = |count| {
            outline_of(
                (0..count)
                    .map(|page| bookmark(0, "x", to_page(page)))
                    .collect(),
            )
        };
        assert_eq!(
            parts_to_write(&each(MAX_SPLIT_FILES), MAX_SPLIT_FILES)
                .unwrap()
                .len(),
            MAX_SPLIT_FILES as usize
        );
        assert_eq!(
            code(&each(MAX_SPLIT_FILES + 1), MAX_SPLIT_FILES + 1),
            ErrorCode::TooManyFiles
        );
    }

    #[test]
    fn a_bookmark_s_title_only_ever_names_a_file_in_the_chosen_folder() {
        let folder = Path::new(r"C:\out");
        let titles = [
            None,
            Some(r"..\..\Windows\evil"),
            Some("C:/Users/x"),
            Some("CON"),
            Some("gpj\u{202E}fdp."),
            Some("Same"),
            Some("Same"),
            Some("\u{200B}..."),
            Some("Long"),
            Some("Last"),
        ];
        let parts = titles
            .iter()
            .enumerate()
            .map(|(index, title)| BookmarkPart {
                title: title.map(|title| match title {
                    "Long" => "字".repeat(500),
                    title => title.to_owned(),
                }),
                pages: vec![index as u32],
            })
            .collect();
        let files = bookmark_targets(folder, "報告", parts, &strings::ZH_TW);
        let names: Vec<String> = files
            .iter()
            .map(|file| {
                assert_eq!(file.path.parent(), Some(folder), "{:?}", file.path);
                file.path
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            names,
            [
                "01-報告-p1.pdf".to_owned(),
                "02-..-..-Windows-evil.pdf".to_owned(),
                "03-C-Users-x.pdf".to_owned(),
                "04-_CON.pdf".to_owned(),
                "05-gpjfdp.pdf".to_owned(),
                "06-Same.pdf".to_owned(),
                "07-Same.pdf".to_owned(),
                "08-報告-p8.pdf".to_owned(),
                format!("09-{}.pdf", "字".repeat(MAX_SPLIT_TITLE_BYTES / 3)),
                "10-Last.pdf".to_owned(),
            ]
        );
    }

    /// Splits pages of the sizes `pages`, which share `shared` bytes that every file has, and
    /// gives the pages and size of each file and how many trial writes it took.
    fn split_sizes(
        pages: &[u64],
        shared: u64,
        max: u64,
    ) -> (Vec<(Vec<u32>, u64)>, ExportDone, u32) {
        let (mut files, mut trials, mut ends) = (Vec::new(), 0, Vec::new());
        let done = split_by_size(
            u32::try_from(pages.len()).unwrap(),
            max,
            |chosen| {
                trials += 1;
                let bytes = shared + chosen.iter().map(|&page| pages[page as usize]).sum::<u64>();
                Ok((bytes, (chosen.to_vec(), bytes)))
            },
            |file, end| {
                files.push(file);
                ends.push(end);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(done.split_files as usize, files.len());
        assert_eq!(ends.last().copied(), u32::try_from(pages.len()).ok());
        let all: Vec<u32> = files.iter().flat_map(|(pages, _)| pages.clone()).collect();
        assert_eq!(all, (0..pages.len() as u32).collect::<Vec<u32>>());
        (files, done, trials)
    }

    #[test]
    fn files_split_by_size_take_as_many_pages_as_fit_and_say_which_could_not() {
        // The whole document fits: one file, one write.
        let (files, _, trials) = split_sizes(&[10; 20], 100, 300);
        assert_eq!((files.len(), trials), (1, 1));
        // Uneven pages and what they share: no file is too large, and none could take one more.
        let mut state = 7u64;
        let uneven: Vec<u64> = (0..400)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                (state >> 33) % 900 + 1
            })
            .collect();
        let (files, done, trials) = split_sizes(&uneven, 500, 5_000);
        assert_eq!(done.split_files_over_size, 0);
        for (pages, bytes) in &files {
            assert!(*bytes <= 5_000);
            if let Some(next) = uneven.get(*pages.last().unwrap() as usize + 1) {
                assert!(bytes + next > 5_000, "{pages:?} has room for one more");
            }
        }
        assert!(
            trials <= files.len() as u32 * (ESTIMATED_TRIALS + 9),
            "{trials}"
        );
        // Pages of one size: few trial writes for each file.
        let (files, _, trials) = split_sizes(&[100; 5_000], 50, 10_050);
        assert_eq!(files.len(), 50);
        assert!(trials <= 200, "{trials}");
        // A page larger than the size is alone, and counted; the pages beside it are as ever.
        let (files, done, _) = split_sizes(&[10, 10, 900, 10, 800], 0, 100);
        let pages: Vec<Vec<u32>> = files.into_iter().map(|(pages, _)| pages).collect();
        assert_eq!(pages, [vec![0, 1], vec![2], vec![3], vec![4]]);
        assert_eq!(done.split_files_over_size, 2);
    }

    #[test]
    fn trial_writes_have_an_upper_bound_even_when_every_estimate_is_wrong() {
        // Almost all of the size is in a few pages: what was measured says nothing of the rest.
        let left = 4_096;
        for boundary in [1, 2, 63, 2_047, 4_000, 4_095] {
            let mut trials = 0;
            let (count, bytes, ()) = fill_file(left, 1_000, left, |count| {
                trials += 1;
                Ok((if count <= boundary { 1 } else { 1 << 40 }, ()))
            })
            .unwrap();
            assert_eq!((count, bytes), (boundary, 1));
            assert!(trials <= ESTIMATED_TRIALS + 12, "{boundary}: {trials}");
        }
    }

    #[test]
    fn a_split_by_size_stops_at_too_many_files_or_an_error_and_keeps_what_it_wrote() {
        let mut placed = 0;
        let error = split_by_size(
            MAX_SPLIT_FILES + 1,
            1,
            |pages| Ok((pages.len() as u64, ())),
            |(), _| {
                placed += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(
            (error.code, placed),
            (ErrorCode::TooManyFiles, MAX_SPLIT_FILES)
        );
        let mut placed = 0;
        let error = split_by_size(
            10,
            1,
            |pages| {
                if pages[0] == 3 {
                    Err(cancelled())
                } else {
                    Ok((pages.len() as u64, ()))
                }
            },
            |(), _| {
                placed += 1;
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!((error.code, placed), (ErrorCode::Cancelled, 3));
    }

    #[test]
    fn only_names_a_split_by_size_may_write_are_asked_about() {
        let dir = std::env::temp_dir().join(format!("pdf-reader-by-size-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mine = ["Report-p1.pdf", "report-P2-10.PDF", "Report-p10.pdf"];
        let others = [
            "Report.pdf",
            "Report-p0.pdf",
            "Report-p11.pdf",
            "Report-p01.pdf",
            "Report-p+1.pdf",
            "Report-p3-2.pdf",
            "Report-p1-2-3.pdf",
            "Report-p1.pdf.txt",
            "Other-p1.pdf",
        ];
        for name in mine.iter().chain(&others) {
            fs::write(dir.join(name), "x").unwrap();
        }
        let mut found: Vec<String> = files_a_split_by_size_may_replace(&dir, "Report", 10)
            .unwrap()
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        found.sort();
        let mut expected = mine.map(str::to_owned);
        expected.sort();
        assert_eq!(found, expected);
        // Windows has one name for these: a capital sigma is the same letter at the end of a word.
        for name in ["ασ-p1.pdf", "ΑΣ-P2.PDF", "straße-p1.pdf"] {
            fs::write(dir.join(name), "x").unwrap();
        }
        let count = |stem| {
            files_a_split_by_size_may_replace(&dir, stem, 10)
                .unwrap()
                .len()
        };
        assert_eq!(count("ΑΣ"), 2);
        assert_eq!(count("STRAßE"), 1);
        assert_eq!(count("STRASSE"), 0);
        fs::write(dir.join("ᾀ-p1.pdf"), "x").unwrap();
        assert_eq!(count("ᾈ"), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn files_are_replaced_whole_and_no_other_file_is_touched() {
        let dir = std::env::temp_dir().join(format!("pdf-reader-export-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("報告.txt");
        fs::write(&file, "old").unwrap();
        // A file of the user's that happens to have the temporary file's name.
        fs::write(dir.join("報告.txt.tmp"), "the user's").unwrap();

        write_whole(&file, "new".as_bytes()).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(
            fs::read_to_string(dir.join("報告.txt.tmp")).unwrap(),
            "the user's"
        );
        let mut names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["報告.txt", "報告.txt.tmp"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_annotation_summary_lists_each_annotation_with_its_page_and_kind() {
        let item =
            |page_index: u32, kind: AnnotationSummaryKind, text: &str| AnnotationSummaryItem {
                id: AnnotationId(1),
                page_index,
                kind,
                rect: Rect {
                    x0: 72.0,
                    y0: 72.0,
                    x1: 200.0,
                    y1: 90.0,
                },
                text: text.to_owned(),
                author: None,
                date: None,
                replies: Vec::new(),
            };
        let summary = AnnotationSummary {
            items: vec![
                item(0, AnnotationSummaryKind::Note, "第一行\n\n- second *line*"),
                item(
                    0,
                    AnnotationSummaryKind::Highlight,
                    "Privacy-first PDF Reader",
                ),
                item(0, AnnotationSummaryKind::Highlight, ""),
                item(0, AnnotationSummaryKind::Underline, "Underline text"),
                item(0, AnnotationSummaryKind::StrikeOut, "StrikeOut text"),
                item(0, AnnotationSummaryKind::Squiggly, "Squiggly text"),
                item(
                    2,
                    AnnotationSummaryKind::TextBox,
                    "1. <b>#1</b> [x](y) a_b \\ c|d",
                ),
                item(2, AnnotationSummaryKind::Callout, "圖說內容"),
                item(2, AnnotationSummaryKind::Ink, ""),
                item(2, AnnotationSummaryKind::Stamp, ""),
                item(2, AnnotationSummaryKind::Rectangle, ""),
                item(2, AnnotationSummaryKind::Ellipse, ""),
                item(2, AnnotationSummaryKind::Line, ""),
                item(2, AnnotationSummaryKind::Arrow, ""),
                item(2, AnnotationSummaryKind::Polygon, ""),
                item(2, AnnotationSummaryKind::PolyLine, ""),
            ],
            truncated: false,
        };
        let zh = &strings::ZH_TW;
        assert_eq!(
            annotation_summary_file(&summary, false, Some("報告.pdf"), zh),
            "報告.pdf\n\
             \n\
             第 1 頁｜附註：第一行\n\
             \n\
             \x20 - second *line*\n\
             第 1 頁｜螢光筆標示：Privacy-first PDF Reader\n\
             第 1 頁｜螢光筆標示\n\
             第 1 頁｜底線標示：Underline text\n\
             第 1 頁｜刪除線標示：StrikeOut text\n\
             第 1 頁｜波浪線標示：Squiggly text\n\
             \n\
             第 3 頁｜文字方塊：1. <b>#1</b> [x](y) a_b \\ c|d\n\
             第 3 頁｜圖說：圖說內容\n\
             第 3 頁｜手繪線條\n\
             第 3 頁｜印章\n\
             第 3 頁｜矩形\n\
             第 3 頁｜橢圓\n\
             第 3 頁｜直線\n\
             第 3 頁｜箭頭\n\
             第 3 頁｜多邊形\n\
             第 3 頁｜折線\n"
        );
        assert_eq!(
            annotation_summary_file(&summary, true, Some("報告_v2.pdf"), zh),
            "# 報告\\_v2.pdf\n\
             \n\
             ## 第 1 頁\n\
             \n\
             - **附註**：第一行\\\n\
             \x20 \\- second \\*line\\*\n\
             - **螢光筆標示**：Privacy-first PDF Reader\n\
             - **螢光筆標示**\n\
             - **底線標示**：Underline text\n\
             - **刪除線標示**：StrikeOut text\n\
             - **波浪線標示**：Squiggly text\n\
             \n\
             ## 第 3 頁\n\
             \n\
             - **文字方塊**：1\\. \\<b\\>\\#1\\</b\\> \\[x\\](y) a\\_b \\\\ c\\|d\n\
             - **圖說**：圖說內容\n\
             - **手繪線條**\n\
             - **印章**\n\
             - **矩形**\n\
             - **橢圓**\n\
             - **直線**\n\
             - **箭頭**\n\
             - **多邊形**\n\
             - **折線**\n"
        );
        // Without the name, and a summary that stopped before the end says so.
        let cut = AnnotationSummary {
            items: vec![item(4, AnnotationSummaryKind::Ink, "")],
            truncated: true,
        };
        assert_eq!(
            annotation_summary_file(&cut, false, None, zh),
            format!("第 5 頁｜手繪線條\n\n{}\n", zh.annotation_summary_truncated)
        );
        assert_eq!(
            annotation_summary_file(&cut, true, None, zh),
            format!(
                "## 第 5 頁\n\n- **手繪線條**\n\n{}\n",
                zh.annotation_summary_truncated
            )
        );
        assert_eq!(
            annotation_summary_file(&cut, false, Some("report.pdf"), &strings::EN),
            format!(
                "report.pdf\n\nPage 5 | Drawing\n\n{}\n",
                strings::EN.annotation_summary_truncated
            )
        );
        assert_eq!(
            annotation_summary_file(&cut, true, Some("report.pdf"), &strings::EN),
            format!(
                "# report.pdf\n\n## Page 5\n\n- **Drawing**\n\n{}\n",
                strings::EN.annotation_summary_truncated
            )
        );
    }

    #[test]
    fn markdown_escapes_leave_ordinary_text_alone() {
        assert_eq!(
            escape_markdown("隱私優先的 PDF 閱讀器"),
            "隱私優先的 PDF 閱讀器"
        );
        assert_eq!(escape_markdown("+1 = 2"), "\\+1 = 2");
        assert_eq!(escape_markdown("=== title"), "\\=== title");
        assert_eq!(escape_markdown("2024) done"), "2024\\) done");
        assert_eq!(escape_markdown("2024 done."), "2024 done.");
        assert_eq!(escape_markdown("> quote"), "\\> quote");
        assert_eq!(escape_markdown("&amp;"), "\\&amp;");
    }

    #[test]
    fn an_annotation_summary_is_written_whole_with_windows_line_ends() {
        let dir = std::env::temp_dir().join(format!("pdf-reader-summary-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("報告（註解摘要）.md");
        write_annotation_summary(&file, "# 報告\n\n- **螢光筆**：重點\r\n").unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "# 報告\r\n\r\n- **螢光筆**：重點\r\n"
        );
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["報告（註解摘要）.md"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_xfdf_export_is_written_whole_utf8() {
        let dir = std::env::temp_dir().join(format!("pdf-reader-xfdf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("報告（註解）.xfdf");
        let content = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<xfdf>test</xfdf>\n";
        write_xfdf(&file, content).unwrap();
        let read = fs::read_to_string(&file).unwrap();
        assert_eq!(read, content);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_text_file_has_the_lines_of_each_page_and_says_which_have_none() {
        let line = |text: &str| TextLine {
            text: text.to_owned(),
            quad: Quad {
                ul: Point { x: 0.0, y: 0.0 },
                ur: Point { x: 1.0, y: 0.0 },
                ll: Point { x: 0.0, y: 1.0 },
                lr: Point { x: 1.0, y: 1.0 },
            },
            edges: Vec::new(),
        };
        let page = |lines: Vec<TextLine>| PageText {
            lines,
            truncated: false,
            recognised: false,
        };
        let text = text_file(
            &[
                page(vec![line("Privacy-first PDF Reader"), line("隱私優先")]),
                page(Vec::new()),
            ],
            &strings::ZH_TW,
        );
        assert_eq!(
            text,
            format!(
                "Privacy-first PDF Reader\r\n隱私優先\r\n\u{c}{}\r\n\u{c}",
                strings::ZH_TW.no_text_layer_page
            )
        );
        let en_text = text_file(&[page(Vec::new())], &strings::EN);
        assert_eq!(en_text, "(This page has no text layer)\r\n\u{c}");
    }

    #[test]
    fn compare_text_file_formatting_and_escapes() {
        use ipc_contract::types::TextDiffItem;

        let result = CompareTextResult {
            items: vec![
                TextDiffItem {
                    page_a: 0,
                    page_b: 0,
                    deleted: "Party *Beta*".to_string(),
                    inserted: "Party _Gamma_".to_string(),
                    truncated: false,
                },
                TextDiffItem {
                    page_a: 1,
                    page_b: 2,
                    deleted: "$100".to_string(),
                    inserted: "$200".to_string(),
                    truncated: false,
                },
            ],
            identical: false,
            empty: false,
            empty_a: false,
            empty_b: false,
            recognised: true,
            page_text_truncated: true,
            truncated: false,
        };

        let zh = &strings::ZH_TW;
        let txt = compare_text_file(&result, false, "v1.pdf", "v2.pdf", zh);
        assert!(txt.contains(&zh.compare_title("v1.pdf", "v2.pdf")));
        assert!(txt.contains(&format!(
            "1. {}",
            zh.compare_item_header(1, "v1.pdf", 1, "v2.pdf")
        )));
        assert!(txt.contains(&format!("  - {}：Party *Beta*", zh.compare_label_deleted)));
        assert!(txt.contains(&format!("  + {}：Party _Gamma_", zh.compare_label_inserted)));
        assert!(txt.contains(&format!(
            "2. {}",
            zh.compare_item_header(2, "v1.pdf", 3, "v2.pdf")
        )));
        assert!(txt.contains(zh.compare_recognised_note));
        assert!(txt.contains(zh.compare_page_text_truncated));

        let md = compare_text_file(&result, true, "v1.pdf", "v2.pdf", zh);
        assert!(md.contains(&format!(
            "# {}",
            escape_markdown(&zh.compare_title("v1.pdf", "v2.pdf"))
        )));
        assert!(md.contains(&format!(
            "## 1. {}",
            escape_markdown(&zh.compare_item_header(1, "v1.pdf", 1, "v2.pdf"))
        )));
        assert!(md.contains(&format!(
            "- **{}**：~~Party \\*Beta\\*~~",
            zh.compare_label_deleted
        )));
        assert!(md.contains(&format!(
            "- **{}**：Party \\_Gamma\\_",
            zh.compare_label_inserted
        )));
        assert!(md.contains(zh.compare_recognised_note));
        assert!(md.contains(zh.compare_page_text_truncated));

        // Test one side has no text notice
        let one_side_empty = CompareTextResult {
            empty_a: true,
            empty_b: false,
            page_text_truncated: false,
            ..result.clone()
        };
        let txt_empty = compare_text_file(&one_side_empty, false, "v1.pdf", "v2.pdf", zh);
        assert!(txt_empty.contains(&zh.compare_no_text_one_side("v1.pdf")));
        assert!(md.contains("# v1.pdf 與 v2.pdf（文字比較）"));
        assert!(md.contains("## 1. 第 1 頁（v1.pdf）/ 第 1 頁（v2.pdf）"));
        assert!(md.contains("- **刪除**：~~Party \\*Beta\\*~~"));
        assert!(md.contains("- **新增**：Party \\_Gamma\\_"));
        assert!(md.contains(zh.compare_recognised_note));

        // English comparison output uses ASCII punctuation and English phrasing
        let en = &strings::EN;
        let en_txt = compare_text_file(&result, false, "v1.pdf", "v2.pdf", en);
        assert!(en_txt.contains("v1.pdf vs v2.pdf (Text Comparison)"));
        assert!(en_txt.contains("1. Page 1 (v1.pdf) / Page 1 (v2.pdf)"));
        assert!(en_txt.contains("  - Deleted: Party *Beta*"));
        assert!(en_txt.contains("  + Added: Party _Gamma_"));
        let en_md = compare_text_file(&result, true, "v1.pdf", "v2.pdf", en);
        assert!(en_md.contains("- **Deleted**: ~~Party \\*Beta\\*~~"));
        assert!(en_md.contains("- **Added**: Party \\_Gamma\\_"));
        let en_one_side = compare_text_file(&one_side_empty, false, "v1.pdf", "v2.pdf", en);
        assert!(en_one_side.contains("(\"v1.pdf\" contains no comparable text"));
    }
}
