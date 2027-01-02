//! Safe wrapper around MuPDF for opening PDFs and rendering pages (MVP-03).
//!
//! MuPDF is built without its JavaScript engine (`FZ_ENABLE_JS=0`, see
//! docs/architecture/mupdf-binding.md), so no PDF script can run even if something asked for it.
//! Nothing in this crate may call `PdfDocument::enable_js`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};

use ipc_contract::limits::{
    MAX_DOCUMENT_BYTES, MAX_JPEG_BYTES, MAX_NEW_PASSWORD_BYTES, MAX_OUTLINE_DEPTH,
    MAX_OUTLINE_ITEMS, MAX_PAGE_COUNT, MAX_PASSWORD_BYTES, MAX_PNG_BYTES, MAX_SOURCE_BYTES,
    MAX_TIFF_BYTES,
};
use ipc_contract::raster::check_region;
use ipc_contract::types::{
    BlockedAction, BookmarkId, DocumentPermissions, ImageQuality, PageSize, PageText as TextLayer,
    Point, Quad, RasterRegion, Restrictions, Rotation, SanitizeOptions, SanitizeReport,
    SecurityReport,
};
use ipc_contract::worker::{InsertedTextBox, SourceTextBox};
use mupdf::pdf::{
    Encryption, InsertPdfOptions, InsertPosition, PageSelection, PdfDocument as MuPdfDocument,
    PdfObject, PdfWriteOptions, Permission,
};
use mupdf::{
    Colorspace, Device, Document, IRect, ImageFormat, Matrix, Page, Pixmap, TextPageFlags,
};

use crate::compress;
use crate::owner_password;
use crate::scan::{self, ScanBudget};
use crate::search::{PageSearch, PageText};
use crate::text_layer::TextLayerBuilder;
use crate::tiff;
use thiserror::Error;

/// The deepest page tree a document's edits may walk (ADR 0013, Issue #544).
///
/// Bounded like outline depth (`MAX_OUTLINE_DEPTH`): deeper than this is treated as corrupted,
/// preventing infinite loops or excessive recursion in MuPDF when modifying the page tree.
pub const MAX_PAGE_TREE_DEPTH: usize = 64;

/// The maximum number of page tree nodes visited when validating the page tree (Issue #544).
///
/// Bounded by document page limits: a document has at most [`MAX_PAGE_COUNT`] pages, so a page
/// tree cannot contain more intermediate nodes than this without being corrupted.
pub const MAX_PAGE_TREE_NODES: usize = MAX_PAGE_COUNT as usize;

/// The maximum number of `/Kids` entries inspected across the entire page tree when
/// validating (Issue #544).
///
/// In a well-formed page tree, the total number of `/Kids` array entries across all
/// intermediate nodes is at most the number of pages plus the number of intermediate nodes.
/// Bounded by 2 * [`MAX_PAGE_COUNT`].
pub const MAX_PAGE_TREE_KIDS: usize = 2 * MAX_PAGE_COUNT as usize;

/// The deepest page labels number tree a document's edits may walk (ADR 0013, Issue #566).
///
/// Bounded like outline depth (`MAX_OUTLINE_DEPTH`) and page tree depth (`MAX_PAGE_TREE_DEPTH`):
/// deeper than this is treated as corrupted, preventing excessive recursion when modifying page labels.
pub const MAX_PAGE_LABELS_DEPTH: usize = 64;

/// The maximum number of page label tree nodes visited when validating page labels (Issue #566).
///
/// Bounded by document page limits: a document has at most [`MAX_PAGE_COUNT`] pages, so a page
/// label tree cannot contain more nodes than this without being corrupted.
pub const MAX_PAGE_LABELS_NODES: usize = MAX_PAGE_COUNT as usize;

/// The maximum number of `/Kids` and `/Nums` entries inspected across the entire page label
/// tree when validating (Issue #566).
///
/// In a well-formed page label tree, the total number of `/Kids` and `/Nums` array entries
/// is bounded by 2 * [`MAX_PAGE_COUNT`].
pub const MAX_PAGE_LABELS_ITEMS: usize = 2 * MAX_PAGE_COUNT as usize;

mod accessibility;
mod annotations;
mod attachments;
mod blocks;
mod create;
mod crop;
mod damage;
mod deskew;
mod docx;
mod edit_text;
mod form_data;
mod form_detection;
mod form_edits;
mod forms;
mod identifier;
mod layers;
mod merge_annotations;
mod ocr;
mod page_labels;
mod page_marks;
mod page_overlay;
mod personal_data;
mod properties;
mod recognised_text;
mod redaction;
mod redaction_alt_text;
mod sanitize;
mod scan_page;
mod searchable_copy;

pub use blocks::PageBlocks;
pub use create::{Created, PdfBuilder};
pub use identifier::write_identifier;
pub use ocr::OcrKnown;
pub use outline::{MergedOutlineEntry, SourceOutlineInput, build_merged_outline};
pub use recognised_text::is_app_glyphless_font;
pub use scan_page::{PreparedScanPage, ScanPdfAssembler, build_scan_page};
pub use searchable_copy::SearchableCopy;

pub mod links;
mod outline;
mod signatures;
mod signing;
mod stamp_image;
mod text_box;
mod watermark;
mod xfdf;
mod xfdf_import;

pub use signatures::{SignatureField, SignatureFields};
pub use signing::{PreparedSignature, prepare_signature};
pub use stamp_image::{StampPicture, prepare_stamp_picture};
pub use text_box::{
    TextBoxFont, TextBoxMade, TextBoxSpec, inspect_font, prepare_text_box, prepare_text_boxes,
};

/// The bundled Droid Sans Fallback font, for fuzzing text boxes and watermarks.
pub fn bundled_font() -> &'static [u8] {
    mupdf_fonts_droid::find_by_name("Droid Sans Fallback", false, false)
        .expect("the bundled font")
        .data
}

/// A prepared text box model for fuzzing.
pub fn sample_text_box_model(text: &str) -> Option<ipc_contract::worker::TextBoxModel> {
    let font = TextBoxFont {
        bytes: bundled_font(),
        face: 0,
        name: "Droid Sans Fallback",
    };
    prepare_text_box(&font, text).ok()
}

/// A prepared 1x1 stamp picture PNG for fuzzing.
pub fn sample_stamp_png() -> Vec<u8> {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    prepare_stamp_picture(TINY_PNG)
        .map(|p| p.png)
        .unwrap_or_default()
}

/// Most form fields looked at to find a signature (`PdfDocument::is_signed`).
const MAX_FORM_FIELDS: usize = 10_000;

/// Quality of exported JPEG pages (#111), 1 to 100: text stays sharp, the file far smaller than
/// the PNG of the same page.
const JPEG_QUALITY: u8 = 90;

/// PDF files must start with this header within the first 1024 bytes (PDF 1.7, 7.5.2).
const PDF_HEADER: &[u8] = b"%PDF-";
const HEADER_SEARCH_BYTES: usize = 1024;

/// Render scale bounds (mirrors `ipc_contract::limits`).
pub const MIN_RENDER_SCALE: f32 = 0.01;
pub const MAX_RENDER_SCALE: f32 = 64.0;

/// Largest raster the engine produces, checked before MuPDF allocates it
/// (mirrors `ipc_contract::limits::MAX_RASTER_PIXELS`).
pub const MAX_RASTER_PIXELS: u64 = 4096 * 4096;

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("not a PDF document")]
    NotPdf,
    #[error("the document needs a password")]
    Encrypted,
    #[error("the password does not open the document")]
    WrongPassword,
    #[error("the document's encryption is not supported")]
    UnsupportedEncryption,
    #[error("page {0} does not exist")]
    PageOutOfRange(u32),
    #[error("layer {0} does not exist")]
    InvalidLayerIndex(u32),
    #[error("render scale must be between {MIN_RENDER_SCALE} and {MAX_RENDER_SCALE}")]
    InvalidScale,
    #[error("rotation must be 0, 90, 180 or 270 degrees")]
    InvalidRotation,
    #[error("invalid edit: {0}")]
    InvalidEdit(&'static str),
    #[error("a document keeps at least one page")]
    NoPageLeft,
    #[error("a document has at most {MAX_PAGE_COUNT} pages")]
    TooManyPages,
    #[error("a {width} x {height} render exceeds the raster limit")]
    TooLarge { width: u64, height: u64 },
    #[error("the region is not a part of the page within the raster limits")]
    InvalidRegion,
    #[error("could not write the file: {0}")]
    Write(io::Error),
    /// Nothing can be appended to a document that was written since it was opened.
    #[error("the document was already written since it was opened")]
    AlreadyWritten,
    #[error("could not encode the image: {0}")]
    Encode(String),
    #[error("an encrypted document has no privacy export: its copy could not be encrypted again")]
    EncryptedCopy,
    /// The author of a document forbids what was asked (MVP-19).
    #[error("the document's author does not allow this: {0}")]
    NotAllowed(&'static str),
    #[error("the document has too many objects to clean")]
    TooComplex,
    #[error("the page has no area")]
    NoArea,
    #[error("invalid picture: {0}")]
    InvalidPicture(&'static str),
    /// The font of a text box cannot be used (B2-28, ADR 0018).
    #[error("the font cannot be used: {0:?}")]
    Font(ipc_contract::types::FontRefusal),
    /// The text of a text box needs a script the worker does not set (B2-28, ADR 0018).
    #[error("the text needs a script that a text box cannot set")]
    UnsupportedText,
    /// The font of a text box cut to its words is larger than a document keeps (B2-28).
    #[error("the font cut to the words is too large")]
    SubsetTooLarge,
    #[error("the picture is too large")]
    PictureTooLarge,
    #[error("the result is larger than it may be")]
    OutputTooLarge,
    /// A file a PDF is to be made of that MuPDF cannot read, or that has nothing in it (B3-03).
    #[error("cannot make a PDF of this file: {0}")]
    InvalidSource(&'static str),
    /// A picture of the document is stored in a way the metadata cannot be taken out of without
    /// changing the picture (B3-04, [`crate::exif`]): its copy is not made.
    #[error("a picture's metadata cannot be taken out of it")]
    PictureNotCleaned,
    /// The document is signed, and its file was to be written to (B3-05, ADR 0010).
    #[error(
        "the document is signed: writing to its file would show in every check of its signatures"
    )]
    Signed,
    /// The file could not be opened as it is, only repaired, so nothing can be appended to it
    /// (B3-05, ADR 0010).
    #[error("the file was repaired to be opened: nothing can be appended to it")]
    NotAppendable,
    /// The file is damaged in a way MuPDF only found after opening it, and repairing it took pages,
    /// fields or edits away (#958): nothing is written, and the document is opened again.
    #[error("the file is damaged, and repairing it took something away")]
    Damaged,
    #[error("the active-content check found remaining items after sanitization")]
    SanitizeCheckFailed,
    #[error("the page tree is corrupted: /Parent chain does not end")]
    CorruptedPageTree,
    #[error("the page labels tree is corrupted")]
    CorruptedPageLabels,
    /// An edit changed the page and then found it not as it should be (B7-13): the document is
    /// opened again without it.
    #[error("the edit did not come out as it should: {0}")]
    EditNotVerified(&'static str),
    #[error("MuPDF: {0}")]
    MuPdf(#[from] mupdf::Error),
}

/// A rendered page: opaque RGBA8, rows top to bottom, no padding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// A pixmap without alpha as the opaque RGBA rows of the raster contract.
fn opaque_rgba(pixmap: &Pixmap) -> RenderedPage {
    let (width, height) = (pixmap.width(), pixmap.height());
    let channels = usize::from(pixmap.n());
    let stride = usize::try_from(pixmap.stride()).unwrap_or(0);
    let row_bytes = width as usize * channels;
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for row in pixmap.samples().chunks_exact(stride.max(1)) {
        for pixel in row[..row_bytes].chunks_exact(channels) {
            rgba.extend_from_slice(&pixel[..3]);
            rgba.push(255);
        }
    }
    RenderedPage {
        width,
        height,
        rgba,
    }
}

/// Where an outline entry points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutlineTarget {
    None,
    /// 0-based page number (not yet checked against the page count).
    Page(u32),
    /// A URI action; the caller decides whether it may ever be offered.
    Uri(String),
    /// An action that is never performed. `target` is raw PDF text (a file name, for example).
    Blocked {
        action: BlockedAction,
        target: Option<String>,
    },
}

/// One outline entry, in reading order (a parent before its children).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEntry {
    pub id: BookmarkId,
    /// Raw title from the PDF; the caller cleans it before showing it.
    pub title: String,
    pub depth: u16,
    pub target: OutlineTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DocumentOutline {
    pub entries: Vec<OutlineEntry>,
    /// Entries beyond `max_items` or deeper than `max_depth` were left out.
    pub truncated: bool,
}

/// A link annotation: where it is on the page and where it points.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLinkEntry {
    /// Page space (points, origin top left of the page as displayed at 0°), x0 <= x1, y0 <= y1.
    pub rect: [f32; 4],
    pub target: OutlineTarget,
}

/// Where the objects an edit names by their numbers were among all those the app knows by
/// number (`PdfDocument::known_numbers`), before the edit. Made again on the file opened anew, the
/// edit means the same objects only if they are at the same places there.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Named {
    /// Among so many: the places with their numbers.
    At(usize, Vec<(usize, i32)>),
    /// Some are not among them: all are to be the same then. Their hash.
    All(u64),
}

impl Named {
    fn of(known: &[i32], names: &BTreeSet<u32>) -> Self {
        let names: BTreeSet<i32> = names
            .iter()
            .map(|name| i32::try_from(*name).unwrap_or(i32::MAX))
            .collect();
        let numbers = known.iter().copied().enumerate();
        let places: Vec<_> = numbers.filter(|(_, item)| names.contains(item)).collect();
        let found: BTreeSet<i32> = places.iter().map(|(_, item)| *item).collect();
        if found == names {
            Self::At(known.len(), places)
        } else {
            Self::All(hash_of(known))
        }
    }

    /// Whether the same objects have these numbers in a document that knows `known`.
    fn same_in(&self, known: &[i32]) -> bool {
        match self {
            Self::At(len, places) => {
                let names = places.iter().map(|(_, item)| item.unsigned_abs()).collect();
                *len == known.len() && *self == Self::of(known, &names)
            }
            Self::All(hash) => *hash == hash_of(known),
        }
    }
}

fn hash_of(known: &[i32]) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    known.hash(&mut hasher);
    hasher.finish()
}

/// An open PDF document.
pub struct PdfDocument {
    /// The binding's `PdfObject`s do not borrow the document they come from: none may outlive
    /// this field, so they stay local to the methods below.
    doc: MuPdfDocument,
    /// Opened with the owner password: nothing is restricted, as in Acrobat (#88).
    owner: bool,
    /// The text read from pages that are only a picture (B2-10).
    ocr: ocr::OcrPages,
    /// What applying redactions removed since the document was last saved (B2-20): kept only
    /// here, to check the file written next, and wiped once that file has taken its place.
    removed: redaction::Removed,
    /// In-memory text cache for search (Issue #242, D1 Option A).
    text_cache: RefCell<crate::text_cache::TextCache>,
    /// Which redaction marks belong to the same personal data item (Issue #330): kept only in
    /// memory, never written into the PDF.
    redaction_groups: redaction::RedactionGroups,
    /// The document is to be opened again before it changes once more: it was written since it
    /// was opened, as itself or as a copy, or an edit failed after it added objects.
    ///
    /// MuPDF takes its changes as written after any write, but still has the file as it was: an
    /// update appended after that would leave them out, and could point to a place in a file it
    /// is not appended to. And what it added before, such as a font or a picture, it does not add
    /// again: with the same edits made on the file opened anew, objects would have other numbers.
    stale: Cell<bool>,
    /// `reopen_first` asked for that.
    asked: Cell<bool>,
    /// An edit was made since the document was opened, or since its file was replaced.
    edited: bool,
    /// How many edits were made since then, and what those made while the document was `stale`
    /// named by its number (#1031).
    edits: usize,
    named: Vec<(usize, Option<Named>)>,
    /// What is known of damage in the file (#958).
    damage: damage::Damage,
}

impl PdfDocument {
    /// Creates a new empty PDF document in memory (B5-03, ADR 0032).
    pub fn new_blank() -> Result<Self, EngineError> {
        Ok(Self {
            doc: MuPdfDocument::new(),
            damage: damage::Damage::none(),
            owner: false,
            ocr: ocr::OcrPages::new(),
            removed: redaction::Removed::default(),
            text_cache: RefCell::new(crate::text_cache::TextCache::new()),
            redaction_groups: redaction::RedactionGroups::default(),
            stale: Cell::new(false),
            asked: Cell::new(false),
            edited: false,
            edits: 0,
            named: Vec::new(),
        })
    }

    /// Opens a PDF from memory. Encrypted documents are refused (not supported in the MVP).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, EngineError> {
        Self::open(bytes, None)
    }

    /// Opens a PDF from memory. An encrypted one needs `password` (MVP-16): the user or the
    /// owner password, or none at all for a document whose user password is empty.
    pub fn open(bytes: &[u8], password: Option<&str>) -> Result<Self, EngineError> {
        let head = &bytes[..bytes.len().min(HEADER_SEARCH_BYTES)];
        if !head
            .windows(PDF_HEADER.len())
            .any(|window| window == PDF_HEADER)
        {
            return Err(EngineError::NotPdf);
        }
        let mut doc = Document::from_bytes(bytes, "application/pdf").map_err(open_error)?;
        let mut owner = false;
        if doc.needs_password()? {
            let password = password.ok_or(EngineError::Encrypted)?;
            if !doc.authenticate(password)? {
                return Err(EngineError::WrongPassword);
            }
            owner = owner_password::is_owner_password(bytes, password);
        }
        let doc = MuPdfDocument::try_from(doc)?;
        Ok(Self {
            damage: damage::Damage::of(&doc),
            doc,
            owner,
            ocr: ocr::OcrPages::new(),
            removed: redaction::Removed::default(),
            text_cache: RefCell::new(crate::text_cache::TextCache::new()),
            redaction_groups: redaction::RedactionGroups::default(),
            stale: Cell::new(false),
            asked: Cell::new(false),
            edited: false,
            edits: 0,
            named: Vec::new(),
        })
    }

    pub fn page_count(&self) -> Result<u32, EngineError> {
        Ok(u32::try_from(self.doc.page_count()?).unwrap_or(0))
    }

    /// Page size in PDF points, before any view rotation.
    pub fn page_size(&self, index: u32) -> Result<(f32, f32), EngineError> {
        let bounds = self.load_page(index)?.bounds()?;
        Ok((bounds.x1 - bounds.x0, bounds.y1 - bounds.y0))
    }

    /// Active content and remote references in the document (see [`scan`]). Nothing is run.
    pub fn active_content(&self, budget: ScanBudget) -> SecurityReport {
        match self.doc.catalog() {
            Ok(catalog) => scan::scan(catalog, budget),
            Err(_) => SecurityReport {
                findings: Vec::new(),
                scan_complete: false,
                remote_addresses: Vec::new(),
            },
        }
    }

    /// What the author allows (MVP-19), from the encryption dictionary's `/P` and `/R`.
    /// MuPDF's own `permissions()` cannot be used: the binding turns any `/P` with the reserved
    /// bits set, that is every real one, into "everything allowed".
    ///
    /// As in Acrobat, whoever opened the file with the owner password has no restrictions (#88,
    /// docs/architecture/encryption.md).
    pub fn permissions(&self) -> DocumentPermissions {
        if self.owner {
            return DocumentPermissions::ALL;
        }
        let Some(encrypt) = self
            .doc
            .trailer()
            .ok()
            .and_then(|trailer| trailer.get_dict("Encrypt").ok().flatten())
        else {
            return DocumentPermissions::ALL;
        };
        let int = |key: &str| {
            encrypt
                .get_dict(key)
                .ok()
                .flatten()
                .and_then(|value| value.as_int().ok())
        };
        match int("P") {
            Some(p) => permissions_from(p, int("R")),
            None => DocumentPermissions::ALL,
        }
    }

    /// The permissions in `/P` and `/R`, ignoring whether the file was opened with the owner
    /// password (unlike [`Self::permissions`]).
    pub fn file_permissions(&self) -> DocumentPermissions {
        let Some(encrypt) = self
            .doc
            .trailer()
            .ok()
            .and_then(|trailer| trailer.get_dict("Encrypt").ok().flatten())
        else {
            return DocumentPermissions::ALL;
        };
        let int = |key: &str| {
            encrypt
                .get_dict(key)
                .ok()
                .flatten()
                .and_then(|value| value.as_int().ok())
        };
        match int("P") {
            Some(p) => permissions_from(p, int("R")),
            None => DocumentPermissions::ALL,
        }
    }

    /// Whether the document has an outline with at least one entry (cheap: nothing is walked).
    pub fn has_outline(&self) -> bool {
        (|| -> Result<bool, mupdf::Error> {
            let Some(root) = self.doc.catalog()?.get_dict("Outlines")? else {
                return Ok(false);
            };
            Ok(root.get_dict("First")?.is_some())
        })()
        .unwrap_or(false)
    }

    /// Whether the document has a form with at least one field (B2-09; cheap: nothing is walked).
    pub fn has_form(&self) -> bool {
        (|| -> Result<bool, mupdf::Error> {
            let Some(fields) = self
                .doc
                .catalog()?
                .get_dict("AcroForm")?
                .and_then(|form| form.get_dict("Fields").ok().flatten())
            else {
                return Ok(false);
            };
            Ok(fields.is_array()? && fields.len()? > 0)
        })()
        .unwrap_or(false)
    }

    /// Whether the document defines any layers (`/OCProperties /OCGs` is a non-empty array) (#703).
    /// Errors while reading are treated as `true` so a malformed catalog does not skip the warning.
    pub fn has_layers(&self) -> bool {
        (|| -> Result<bool, mupdf::Error> {
            let Some(props) = self.doc.catalog()?.get_dict("OCProperties")? else {
                return Ok(false);
            };
            if !props.is_dict()? {
                return Ok(!props.is_null()?);
            }
            let Some(ocgs) = props.get_dict("OCGs")? else {
                return Ok(false);
            };
            Ok(ocgs.is_array()? && ocgs.len()? > 0)
        })()
        .unwrap_or(true)
    }

    /// Reads and formats page labels defined in the document (/PageLabels, B5-07).
    ///
    /// Returns `Ok(None)` when there are no labels, when labels are malformed or exceed
    /// the tree bounds, or when every label equals its 1-based physical page number.
    pub fn page_labels(&self) -> Result<Option<Vec<String>>, EngineError> {
        let page_count = self.page_count()?;
        if page_count == 0 {
            return Ok(None);
        }
        let catalog = self.doc.catalog()?;
        let Some(root) = catalog.get_dict("PageLabels")? else {
            return Ok(None);
        };
        page_labels::read_page_labels(&root, page_count as usize)
    }

    /// The outline (table of contents), flattened in reading order, with at most `max_items`
    /// entries no deeper than `max_depth` (0 = top level).
    ///
    /// Walks the outline objects itself instead of using MuPDF's outline loader, which recurses
    /// once per nesting level and rejects the whole outline when a single destination is bad.
    /// Here the walk uses an explicit stack, a node reached a second time (a cycle) ends that
    /// branch, and a broken entry only loses its own target.
    pub fn outline(
        &self,
        max_items: usize,
        max_depth: u16,
    ) -> Result<DocumentOutline, EngineError> {
        let mut outline = DocumentOutline::default();
        let Some(root) = self.doc.catalog()?.get_dict("Outlines")? else {
            return Ok(outline);
        };
        let mut stack: Vec<(PdfObject, u16)> = Vec::new();
        if let Some(first) = root.get_dict("First")? {
            stack.push((first, 0));
        }
        let mut seen = HashSet::new();
        while let Some((node, depth)) = stack.pop() {
            if node.is_indirect()? && !seen.insert(node.as_indirect()?) {
                outline.truncated = true;
                continue;
            }
            if !node.is_dict()? {
                continue;
            }
            if outline.entries.len() == max_items {
                outline.truncated = true;
                break;
            }
            let title = text(node.get_dict("Title")).unwrap_or_default();
            let target = self.action_target(&node);
            let id = BookmarkId(
                node.as_indirect()
                    .ok()
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0),
            );
            outline.entries.push(OutlineEntry {
                id,
                title,
                depth,
                target,
            });
            // The next sibling waits until this entry's children are done (reading order).
            if let Ok(Some(next)) = node.get_dict("Next") {
                stack.push((next, depth));
            }
            if let Ok(Some(first)) = node.get_dict("First") {
                if depth < max_depth {
                    stack.push((first, depth + 1));
                } else {
                    outline.truncated = true;
                }
            }
        }
        Ok(outline)
    }

    /// Where an outline item or a link annotation points: its /Dest, or else its /A action.
    fn action_target(&self, node: &PdfObject) -> OutlineTarget {
        if let Ok(Some(dest)) = node.get_dict("Dest") {
            return self.destination(&dest);
        }
        let Ok(Some(action)) = node.get_dict("A") else {
            return OutlineTarget::None;
        };
        let kind = action
            .get_dict("S")
            .ok()
            .flatten()
            .and_then(|name| name.as_name().ok())
            .unwrap_or_default();
        let blocked = |action_kind: BlockedAction, target: Option<String>| OutlineTarget::Blocked {
            action: action_kind,
            target,
        };
        match kind.as_slice() {
            b"GoTo" => match action.get_dict("D") {
                Ok(Some(dest)) => self.destination(&dest),
                _ => OutlineTarget::None,
            },
            b"URI" => {
                uri_text(action.get_dict("URI")).map_or(OutlineTarget::None, OutlineTarget::Uri)
            }
            b"Launch" => blocked(BlockedAction::Launch, file_name(&action)),
            b"GoToR" => blocked(BlockedAction::RemoteGoTo, file_name(&action)),
            b"GoToE" => blocked(BlockedAction::EmbeddedGoTo, None),
            // Never the script itself: it is not something to show.
            b"JavaScript" => blocked(BlockedAction::JavaScript, None),
            b"SubmitForm" => blocked(BlockedAction::SubmitForm, file_name(&action)),
            b"ImportData" => blocked(BlockedAction::ImportData, file_name(&action)),
            // Viewer navigation such as NextPage: harmless, but not a place to jump to.
            b"Named" => OutlineTarget::None,
            _ => blocked(BlockedAction::Other, None),
        }
    }

    /// A page for an explicit destination ([page /XYZ ...], where the page is a page object or,
    /// in some files, a number) or a named one; anything that does not resolve is no target.
    fn destination(&self, dest: &PdfObject) -> OutlineTarget {
        let page = || -> Result<Option<u32>, mupdf::Error> {
            if dest.is_array()? {
                let Some(first) = dest.get_array(0)? else {
                    return Ok(None);
                };
                let number = if first.is_int()? {
                    first.as_int()?
                } else {
                    self.doc.lookup_page_number(&first)?
                };
                return Ok(u32::try_from(number).ok());
            }
            if dest.is_name()? || dest.is_string()? {
                let name = if dest.is_name()? {
                    String::from_utf8_lossy(&dest.as_name()?).into_owned()
                } else {
                    dest.as_string()?
                };
                let uri = format!("#nameddest={}", percent_encode(&name));
                return Ok(self
                    .doc
                    .resolve_link(&uri)?
                    .map(|link| link.loc.page_number));
            }
            Ok(None)
        };
        match page() {
            Ok(Some(number)) => OutlineTarget::Page(number),
            _ => OutlineTarget::None,
        }
    }

    /// The link annotations of page `index`, in the order of its /Annots, at most `max`.
    ///
    /// Reads the annotations itself rather than using MuPDF's link list, which turns actions
    /// into URIs (a Launch becomes a `file:` link) and so loses what kind of action it was.
    /// An annotation that cannot be read is skipped.
    pub fn page_links(&self, index: u32, max: usize) -> Result<Vec<PageLinkEntry>, EngineError> {
        if index >= self.page_count()? {
            return Err(EngineError::PageOutOfRange(index));
        }
        let page = self
            .doc
            .find_page(i32::try_from(index).unwrap_or(i32::MAX))?;
        let ctm = page.page_ctm()?;
        let Some(annots) = page.get_dict("Annots")? else {
            return Ok(Vec::new());
        };
        if !annots.is_array()? {
            return Ok(Vec::new());
        }
        let mut links = Vec::new();
        for annot in annots.array_iter()? {
            if links.len() == max {
                break;
            }
            let Ok(annot) = annot else { continue };
            if let Ok(Some(link)) = self.link_entry(&annot, &ctm) {
                links.push(link);
            }
        }
        Ok(links)
    }

    pub(crate) fn link_entry(
        &self,
        annot: &PdfObject,
        ctm: &Matrix,
    ) -> Result<Option<PageLinkEntry>, mupdf::Error> {
        let subtype = annot.get_dict("Subtype")?;
        if !annot.is_dict()?
            || subtype.map(|name| name.as_name()).transpose()?.as_deref() != Some(b"Link")
        {
            return Ok(None);
        }
        let Some(rect) = annot.get_dict("Rect")? else {
            return Ok(None);
        };
        let mut numbers = [0.0f32; 4];
        for (slot, value) in numbers.iter_mut().zip(rect.array_iter()?) {
            let value = value?;
            if !value.is_number()? {
                return Ok(None);
            }
            *slot = value.as_float()?;
        }
        if rect.len()? != 4 || numbers.iter().any(|value| !value.is_finite()) {
            return Ok(None);
        }
        // The rectangle is in PDF user space (origin bottom left); map its corners to page space,
        // which also applies the page's /Rotate and crop box.
        let [x0, y0, x1, y1] = numbers;
        let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| ctm.transform_xy(x, y));
        let xs = corners.map(|(x, _)| x);
        let ys = corners.map(|(_, y)| y);
        let min = |values: [f32; 4]| values.into_iter().fold(f32::INFINITY, f32::min);
        let max = |values: [f32; 4]| values.into_iter().fold(f32::NEG_INFINITY, f32::max);
        Ok(Some(PageLinkEntry {
            rect: [min(xs), min(ys), max(xs), max(ys)],
            target: self.action_target(annot),
        }))
    }

    /// Renders a page at `scale` (1.0 = 72 dpi) rotated clockwise by `rotation` degrees.
    pub fn render(
        &self,
        index: u32,
        scale: f32,
        rotation: u16,
    ) -> Result<RenderedPage, EngineError> {
        Ok(opaque_rgba(&self.pixmap(index, scale, rotation)?))
    }

    /// Renders only `region` of the page at `scale` and `rotation` (B3-09): the pixels the whole
    /// page would have there, however large the whole page would be. When `without_annotations` is
    /// true (B7-08), draws page contents and form widgets only, omitting annotations.
    pub fn render_region(
        &self,
        index: u32,
        scale: f32,
        rotation: Rotation,
        region: RasterRegion,
        without_annotations: bool,
    ) -> Result<RenderedPage, EngineError> {
        if !scale.is_finite() || !(MIN_RENDER_SCALE..=MAX_RENDER_SCALE).contains(&scale) {
            return Err(EngineError::InvalidScale);
        }
        let page = self.pdf_page(index)?;
        if !without_annotations {
            annotations::hide_replies_on_page(&page)?;
        }
        let bounds = page.bounds()?;
        let size = PageSize {
            width_pt: bounds.x1 - bounds.x0,
            height_pt: bounds.y1 - bounds.y0,
        };
        check_region(size, scale, rotation, region).map_err(|_| EngineError::InvalidRegion)?;

        let mut ctm = Matrix::new_scale(scale, scale);
        ctm.concat(Matrix::new_rotate(f32::from(rotation.degrees())));
        // Where MuPDF puts the whole page (`fz_new_pixmap_from_page`), and the region in it.
        // MuPDF puts a page's corner at the origin; one out at the edge of an i32 is refused
        // rather than wrapped around.
        let whole = bounds.transform(&ctm).round();
        let past = |from: i32, by: u32| {
            i32::try_from(by)
                .ok()
                .and_then(|by| from.checked_add(by))
                .ok_or(EngineError::InvalidRegion)
        };
        let (x0, y0) = (past(whole.x0, region.x)?, past(whole.y0, region.y)?);
        let area = IRect::new(x0, y0, past(x0, region.width)?, past(y0, region.height)?);
        let mut pixmap = Pixmap::new_with_rect(&Colorspace::device_rgb(), area, false)?;
        // Opaque white under the page, as for a whole page; then the page with its annotations
        // and form fields (`fz_run_page`), or without annotations when editing one inline.
        pixmap.clear_with(255)?;
        {
            let device = Device::from_pixmap(&pixmap)?;
            if without_annotations {
                page.run_contents(&device, &ctm)?;
                page.run_widgets(&device, &ctm)?;
            } else {
                page.run(&device, &ctm)?;
            }
        }
        Ok(opaque_rgba(&pixmap))
    }

    /// The page as a PNG file, unturned, for exporting (B2-04). MuPDF encodes it; the worker never
    /// writes a file.
    pub fn render_png(&self, index: u32, scale: f32) -> Result<Vec<u8>, EngineError> {
        let pixmap = self.pixmap(index, scale, 0)?;
        let mut png = Vec::new();
        pixmap.write_to(&mut png, ImageFormat::PNG)?;
        if png.len() > MAX_PNG_BYTES {
            return Err(EngineError::TooLarge {
                width: u64::from(pixmap.width()),
                height: u64::from(pixmap.height()),
            });
        }
        Ok(png)
    }

    /// The page as a JPEG file (quality [`JPEG_QUALITY`]), unturned, for exporting (#111). The
    /// binding has no JPEG writer, so `jpeg-encoder` makes it: pure Rust, without `unsafe`.
    /// The worker never writes a file.
    pub fn render_jpeg(&self, index: u32, scale: f32) -> Result<Vec<u8>, EngineError> {
        let pixmap = self.pixmap(index, scale, 0)?;
        let (width, height) = (pixmap.width(), pixmap.height());
        let too_large = || EngineError::TooLarge {
            width: u64::from(width),
            height: u64::from(height),
        };
        // A JPEG side is at most 65535 pixels; the raster limit keeps pages far below it.
        let (Ok(jpeg_width), Ok(jpeg_height)) = (u16::try_from(width), u16::try_from(height))
        else {
            return Err(too_large());
        };
        // The encoder takes rows of RGB without padding.
        let channels = usize::from(pixmap.n());
        let stride = usize::try_from(pixmap.stride()).unwrap_or(0);
        let row_bytes = width as usize * channels;
        let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
        for row in pixmap.samples().chunks_exact(stride.max(1)) {
            for pixel in row[..row_bytes].chunks_exact(channels) {
                rgb.extend_from_slice(&pixel[..3]);
            }
        }
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, JPEG_QUALITY)
            .encode(&rgb, jpeg_width, jpeg_height, jpeg_encoder::ColorType::Rgb)
            .map_err(|error| EngineError::Encode(error.to_string()))?;
        if jpeg.len() > MAX_JPEG_BYTES {
            return Err(too_large());
        }
        Ok(jpeg)
    }

    /// The page as a TIFF file, unturned, for exporting (#930): the same pixels as the PNG, without
    /// loss ([`tiff`]). It says the resolution the page is drawn at, which is lower than the one
    /// asked for when the page is too large for it. The worker never writes a file.
    pub fn render_tiff(&self, index: u32, scale: f32) -> Result<Vec<u8>, EngineError> {
        let pixmap = self.pixmap(index, scale, 0)?;
        if pixmap.n() != 3 {
            return Err(EngineError::Encode("the page is not RGB".to_owned()));
        }
        let picture = tiff::Picture {
            samples: pixmap.samples(),
            stride: usize::try_from(pixmap.stride()).unwrap_or(0),
            width: pixmap.width(),
            height: pixmap.height(),
            dots_per_inch: f64::from(scale) * 72.0,
        };
        tiff::encode(&picture, MAX_TIFF_BYTES).map_err(|error| match error {
            tiff::Error::TooLarge => EngineError::TooLarge {
                width: u64::from(picture.width),
                height: u64::from(picture.height),
            },
            tiff::Error::Invalid => EngineError::Encode("the page is not a picture".to_owned()),
        })
    }

    /// The page drawn at `scale` and `rotation`, opaque RGB on white. Oversized pages are refused
    /// before MuPDF allocates anything.
    fn pixmap(&self, index: u32, scale: f32, rotation: u16) -> Result<Pixmap, EngineError> {
        if !scale.is_finite() || !(MIN_RENDER_SCALE..=MAX_RENDER_SCALE).contains(&scale) {
            return Err(EngineError::InvalidScale);
        }
        if !matches!(rotation, 0 | 90 | 180 | 270) {
            return Err(EngineError::InvalidRotation);
        }
        let page = self.pdf_page(index)?;
        annotations::hide_replies_on_page(&page)?;

        let bounds = page.bounds()?;
        let to_px = |points: f32| (f64::from(points) * f64::from(scale)).ceil().max(1.0) as u64;
        let (mut width, mut height) = (to_px(bounds.x1 - bounds.x0), to_px(bounds.y1 - bounds.y0));
        if rotation % 180 == 90 {
            std::mem::swap(&mut width, &mut height);
        }
        if width.saturating_mul(height) > MAX_RASTER_PIXELS {
            return Err(EngineError::TooLarge { width, height });
        }

        let mut ctm = Matrix::new_scale(scale, scale);
        ctm.concat(Matrix::new_rotate(f32::from(rotation)));
        // No alpha: MuPDF paints an opaque white background, which the contract requires. With the
        // extras: the annotations and form fields are part of what the page looks like (what
        // the user added, what prints and what is exported), not only its content.
        Ok(page.to_pixmap(&ctm, &Colorspace::device_rgb(), false, true)?)
    }

    /// Searches one page's text layer for `query` (MVP-10); coordinates are page points with
    /// the origin at the top left, like the page size.
    ///
    /// Subsequent searches reuse the in-memory cached text layer for this page if present,
    /// skipping MuPDF page loading and structured text extraction.
    pub fn search_page(
        &self,
        index: u32,
        query: &str,
        case_sensitive: bool,
        max_hits: usize,
    ) -> Result<PageSearch, EngineError> {
        let mut text = PageText::new(case_sensitive);
        {
            let cache = self.text_cache.borrow();
            if let Some(cached) = cache.get(index) {
                cached.populate(&mut text);
                return Ok(text.search(query, max_hits));
            }
        }

        let text_page = self
            .load_page(index)?
            .to_text_page(TextPageFlags::empty())?;
        let mut cached = crate::text_cache::CachedPageText::new();
        for block in text_page.blocks() {
            for line in block.lines() {
                cached.push_line(
                    line.chars()
                        .filter_map(|ch| ch.char().map(|c| (c, contract_quad(ch.quad())))),
                );
            }
        }
        // A page that is only a picture has the text that was read from it (B2-10).
        if !cached.has_text()
            && let Some(recognised) = self.ocr_text(index)
        {
            for line in &recognised.lines {
                cached.push_line(ocr::char_quads(line));
            }
        }
        // The words of the text boxes (B2-29): annotations are not in MuPDF's text.
        for line in self.text_box_lines(index) {
            cached.push_line(line);
        }
        cached.populate(&mut text);
        let result = text.search(query, max_hits);
        self.text_cache.borrow_mut().insert(index, cached);
        Ok(result)
    }

    /// Clears the in-memory text search cache for all pages (e.g. after edits).
    pub fn clear_text_cache(&self) {
        self.text_cache.borrow_mut().clear();
    }

    /// Invalidates the text cache for a single page (e.g. OCR update for that page).
    pub fn invalidate_page_text_cache(&self, page: u32) {
        self.text_cache.borrow_mut().invalidate_page(page);
    }

    /// Number of pages currently in the in-memory text cache.
    pub fn text_cache_len(&self) -> usize {
        self.text_cache.borrow().len()
    }

    /// Approximate bytes used by the in-memory text cache.
    pub fn text_cache_bytes(&self) -> usize {
        self.text_cache.borrow().bytes_used()
    }

    /// One page's text for selecting and copying (MVP-15): the lines of the same text layer
    /// search uses, in the same page space, up to `max_chars` characters.
    pub fn page_text(&self, index: u32, max_chars: usize) -> Result<TextLayer, EngineError> {
        let text_page = self
            .load_page(index)?
            .to_text_page(TextPageFlags::empty())?;
        let mut layer = TextLayerBuilder::new(max_chars);
        'blocks: for block in text_page.blocks() {
            for line in block.lines() {
                layer.push_line(
                    line.chars()
                        .filter_map(|ch| ch.char().map(|c| (c, contract_quad(ch.quad())))),
                );
                if layer.is_full() {
                    break 'blocks;
                }
            }
        }
        let mut text = layer.finish();
        // A page that is only a picture has the text that was read from it (B2-10).
        if text.lines.is_empty()
            && let Some(recognised) = self.ocr_text(index)
        {
            text = recognised.clone();
        }
        // The words of the text boxes come after (B2-29): annotations are not in MuPDF's text.
        let boxes = self.text_box_lines(index);
        if !boxes.is_empty() {
            let used: usize = text
                .lines
                .iter()
                .map(|line| line.text.chars().count())
                .sum();
            let mut more = TextLayerBuilder::new(max_chars.saturating_sub(used));
            for line in boxes {
                more.push_line(line);
                if more.is_full() {
                    break;
                }
            }
            let more = more.finish();
            text.truncated |= more.truncated;
            text.lines.extend(more.lines);
        }
        Ok(text)
    }

    fn load_page(&self, index: u32) -> Result<Page, EngineError> {
        if index >= self.page_count()? {
            return Err(EngineError::PageOutOfRange(index));
        }
        Ok(self.doc.load_page(index as i32)?)
    }

    /// Turns `pages` clockwise by `degrees` (90, 180 or 270) on top of their rotation, in memory
    /// (ADR 0013). Every page is checked first; if MuPDF fails halfway, the pages already turned
    /// are turned back, so the document is either fully edited or unchanged.
    pub fn rotate_pages(&mut self, pages: &[u32], degrees: u16) -> Result<(), EngineError> {
        if !matches!(degrees, 90 | 180 | 270) {
            return Err(EngineError::InvalidRotation);
        }
        let count = self.page_count()?;
        if let Some(&page) = pages.iter().find(|&&page| page >= count) {
            return Err(EngineError::PageOutOfRange(page));
        }
        let turn = |page: u32, degrees: i32| -> Result<(), EngineError> {
            let mut pdf_page = self.doc.load_pdf_page(page as i32)?;
            let rotation = pdf_page.rotation()?;
            pdf_page.set_rotation((rotation + degrees).rem_euclid(360))?;
            Ok(())
        };
        for (done, &page) in pages.iter().enumerate() {
            if let Err(error) = turn(page, i32::from(degrees)) {
                for &turned in &pages[..done] {
                    let _ = turn(turned, -i32::from(degrees));
                }
                return Err(error);
            }
        }
        self.ocr_turned(pages);
        self.clear_text_cache();
        Ok(())
    }

    /// Removes `pages` (no repeats), leaving at least one (B2-05). Every page is checked first.
    ///
    /// A rewritten file keeps whatever is still referenced, so what only the removed pages had
    /// is taken out too, as ADR 0013 promises:
    /// - their form fields and their part of the structure tree ([`crate::leftovers`], #138);
    /// - every reference to them, or to what was taken out ([`crate::unlink`]): an outline
    ///   entry, link or named destination to a removed page stays, but goes nowhere.
    pub fn delete_pages(&mut self, pages: &[u32]) -> Result<(), EngineError> {
        let count = self.checked_pages(pages)?;
        self.check_page_tree_parents()?;
        self.check_page_labels()?;
        let had_page_labels = self.has_page_labels()?;
        if pages.len() >= count as usize {
            return Err(EngineError::NoPageLeft);
        }
        let deleting: HashSet<u32> = pages.iter().copied().collect();
        let (mut removed, mut kept) = (HashSet::new(), HashSet::new());
        for index in 0..count {
            let number = self.doc.find_page(index as i32)?.as_indirect()?;
            if deleting.contains(&index) {
                removed.insert(number);
            } else {
                kept.insert(number);
            }
        }
        // A damaged page tree can list one page object twice: one still in it is kept.
        removed.retain(|number| *number != 0 && !kept.contains(number));
        let mut gone = crate::leftovers::take_out(&self.doc, &removed)?;
        let selection: Vec<usize> = pages.iter().map(|&page| page as usize).collect();
        self.doc.delete_pages(PageSelection::Pages(selection))?;
        self.ocr_forget(removed.iter().copied());
        self.clear_text_cache();
        gone.extend(&removed);
        crate::unlink::unlink(&self.doc, &gone)?;
        self.strip_unwanted_page_labels(had_page_labels)?;
        Ok(())
    }

    /// Moves `pages` (no repeats) to just before page `before` (the page count: to the end),
    /// together and in their order in the document; the other pages keep theirs (B2-05). If
    /// MuPDF fails halfway, the moves already made are undone.
    pub fn move_pages(&mut self, pages: &[u32], before: u32) -> Result<(), EngineError> {
        let count = self.checked_pages(pages)?;
        if before > count {
            return Err(EngineError::PageOutOfRange(before));
        }
        self.check_page_tree_parents()?;
        self.check_page_labels()?;
        let had_page_labels = self.has_page_labels()?;
        let mut moved = pages.to_vec();
        moved.sort_unstable();
        let len = moved.len() as u32;
        // Where they start once in place: after the pages that stay and come before `before`.
        let start = before - moved.iter().filter(|&&page| page < before).count() as u32;
        // Each page first goes to the end, in order: the ones already there were before it, so
        // it is `index` places nearer the start than it was. Then the block goes to its place.
        let steps = moved
            .iter()
            .enumerate()
            .map(|(index, &page)| (page - index as u32, count - 1))
            .chain((0..len).map(|index| (count - len + index, start + index)))
            .filter(|(from, to)| from != to);
        let mut done = Vec::new();
        for (from, to) in steps {
            if let Err(error) = self.doc.move_page(from as usize, to as usize) {
                for &(from, to) in done.iter().rev() {
                    let _ = self.doc.move_page(to as usize, from as usize);
                }
                return Err(error.into());
            }
            done.push((from, to));
        }
        self.clear_text_cache();
        self.strip_unwanted_page_labels(had_page_labels)?;
        Ok(())
    }

    /// Inserts a blank page at index `at` (the page count: after the last page), upright and
    /// the size page `like` is shown at (B2-05).
    pub fn insert_blank_page(&mut self, at: u32, like: u32) -> Result<(), EngineError> {
        let count = self.page_count()?;
        if at > count {
            return Err(EngineError::PageOutOfRange(at));
        }
        if count >= MAX_PAGE_COUNT {
            return Err(EngineError::TooManyPages);
        }
        self.check_page_tree_parents()?;
        self.check_page_labels()?;
        let had_page_labels = self.has_page_labels()?;
        let size = self.page_size(like)?;
        self.doc.new_page_at(at as i32, size)?;
        self.ocr_forget_page(at);
        self.clear_text_cache();
        self.strip_unwanted_page_labels(had_page_labels)?;
        Ok(())
    }

    /// Checks the pages an edit names (some, none twice, all in the document) and returns the
    /// page count.
    pub(super) fn checked_pages(&self, pages: &[u32]) -> Result<u32, EngineError> {
        if pages.is_empty() {
            return Err(EngineError::InvalidEdit("no pages"));
        }
        if pages.iter().collect::<HashSet<_>>().len() != pages.len() {
            return Err(EngineError::InvalidEdit("a page appears twice"));
        }
        let count = self.page_count()?;
        if let Some(&page) = pages.iter().find(|&&page| page >= count) {
            return Err(EngineError::PageOutOfRange(page));
        }
        Ok(count)
    }

    /// Checks that the page tree terminates without cycles and within [`MAX_PAGE_TREE_DEPTH`]
    /// (ADR 0013, Issue #544).
    ///
    /// Walks down from the catalog's `/Pages` root along `/Kids` with an explicit stack, bounded
    /// by [`MAX_PAGE_TREE_DEPTH`], [`MAX_PAGE_TREE_NODES`], and [`MAX_PAGE_TREE_KIDS`]. For each
    /// `/Type /Pages` node and page node encountered, verifies that the `/Parent` chain terminates
    /// without cycles.
    pub fn check_page_tree_parents(&self) -> Result<(), EngineError> {
        let Some(root) = self.doc.catalog()?.get_dict("Pages")? else {
            return Ok(());
        };
        if !root.is_dict()? {
            return Ok(());
        }

        let mut stack = vec![(root.clone(), 1)];
        let mut visited_pages_nodes = HashSet::new();
        let mut verified_parents = HashMap::new();
        let mut pages_node_count = 0;
        let mut total_kids_inspected = 0;

        if root.is_indirect()? {
            visited_pages_nodes.insert(root.as_indirect()?);
        }

        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_PAGE_TREE_DEPTH {
                return Err(EngineError::CorruptedPageTree);
            }

            pages_node_count += 1;
            if pages_node_count > MAX_PAGE_TREE_NODES {
                return Err(EngineError::CorruptedPageTree);
            }

            self.walk_parent_chain(&node, &mut verified_parents)?;

            let Some(kids) = node.get_dict("Kids")? else {
                continue;
            };
            if !kids.is_array()? {
                continue;
            }

            let len = kids.len()?;
            if len > MAX_PAGE_TREE_KIDS.saturating_sub(total_kids_inspected) {
                return Err(EngineError::CorruptedPageTree);
            }
            for i in (0..len).rev() {
                total_kids_inspected += 1;
                if total_kids_inspected > MAX_PAGE_TREE_KIDS {
                    return Err(EngineError::CorruptedPageTree);
                }
                let Some(kid) = kids.get_array(i32::try_from(i).unwrap_or(i32::MAX))? else {
                    continue;
                };
                if !kid.is_dict()? {
                    continue;
                }

                let Some(grandkids) = kid.get_dict("Kids")? else {
                    continue;
                };
                if !grandkids.is_array()? {
                    continue;
                }

                let is_pages = match kid.get_dict("Type")? {
                    Some(t) if t.is_name()? => t.as_name()? == b"Pages",
                    Some(_) => false,
                    None => true,
                };

                if is_pages {
                    if kid.is_indirect()? {
                        let id = kid.as_indirect()?;
                        if !visited_pages_nodes.insert(id) {
                            continue;
                        }
                    }
                    stack.push((kid, depth + 1));
                }
            }
        }

        if let Ok(page_0) = self.doc.find_page(0) {
            self.walk_parent_chain(&page_0, &mut verified_parents)?;
        }

        Ok(())
    }

    fn walk_parent_chain(
        &self,
        start: &PdfObject,
        verified: &mut HashMap<i32, usize>,
    ) -> Result<(), EngineError> {
        let mut chain = Vec::new();
        let mut chain_set = HashSet::new();
        let mut curr = Some(start.clone());
        let mut depth = 0;
        let mut base_dist = 0;

        while let Some(node) = curr {
            depth += 1;
            if depth > MAX_PAGE_TREE_DEPTH {
                return Err(EngineError::CorruptedPageTree);
            }

            if node.is_indirect()? {
                let n = node.as_indirect()?;
                if let Some(&dist) = verified.get(&n) {
                    if depth.saturating_add(dist).saturating_sub(1) > MAX_PAGE_TREE_DEPTH {
                        return Err(EngineError::CorruptedPageTree);
                    }
                    base_dist = dist;
                    break;
                }
                if !chain_set.insert(n) {
                    return Err(EngineError::CorruptedPageTree);
                }
                chain.push(n);
            }

            curr = match node.get_dict("Parent")? {
                Some(parent) if parent.is_dict()? => Some(parent),
                _ => None,
            };
        }

        let mut current_dist = base_dist;
        for &n in chain.iter().rev() {
            current_dist += 1;
            verified.insert(n, current_dist);
        }
        Ok(())
    }

    /// Checks that the page labels number tree terminates without cycles or shared nodes and
    /// within [`MAX_PAGE_LABELS_DEPTH`], [`MAX_PAGE_LABELS_NODES`], and [`MAX_PAGE_LABELS_ITEMS`]
    /// (Issue #566).
    ///
    /// Walks down from the catalog's `/PageLabels` root along `/Kids` with an explicit stack.
    /// Traversal follows the path taken by the engine when adjusting page labels on page edits:
    /// inspecting `/Kids` and `/Nums` at each node. Any indirect object visited more than once
    /// (cycles or shared nodes) or exceeding depth/node/entry limits is rejected as corrupted.
    pub fn check_page_labels(&self) -> Result<(), EngineError> {
        let Some(root) = self.doc.catalog()?.get_dict("PageLabels")? else {
            return Ok(());
        };
        if root.is_null()? {
            return Ok(());
        }
        if !root.is_dict()? {
            return Err(EngineError::CorruptedPageLabels);
        }

        let mut stack = vec![(root.clone(), 1)];
        let mut visited = HashSet::new();
        let mut total_nodes = 0;
        let mut total_items = 0;

        if root.is_indirect()? {
            visited.insert(root.as_indirect()?);
        }

        while let Some((node, depth)) = stack.pop() {
            if depth > MAX_PAGE_LABELS_DEPTH {
                return Err(EngineError::CorruptedPageLabels);
            }

            total_nodes += 1;
            if total_nodes > MAX_PAGE_LABELS_NODES {
                return Err(EngineError::CorruptedPageLabels);
            }

            if !node.is_dict()? {
                continue;
            }

            if let Some(nums) = node.get_dict("Nums")? {
                if nums.is_indirect()? {
                    let id = nums.as_indirect()?;
                    if !visited.insert(id) {
                        return Err(EngineError::CorruptedPageLabels);
                    }
                }
                if nums.is_array()? {
                    let len = nums.len()?;
                    if len > MAX_PAGE_LABELS_ITEMS.saturating_sub(total_items) {
                        return Err(EngineError::CorruptedPageLabels);
                    }
                    total_items += len;
                }
            }

            if let Some(kids) = node.get_dict("Kids")? {
                if kids.is_indirect()? {
                    let id = kids.as_indirect()?;
                    if !visited.insert(id) {
                        return Err(EngineError::CorruptedPageLabels);
                    }
                }
                if kids.is_array()? {
                    let len = kids.len()?;
                    if len > MAX_PAGE_LABELS_ITEMS.saturating_sub(total_items) {
                        return Err(EngineError::CorruptedPageLabels);
                    }
                    total_items += len;

                    for i in (0..len).rev() {
                        let Some(kid) = kids.get_array(i32::try_from(i).unwrap_or(i32::MAX))?
                        else {
                            continue;
                        };
                        if kid.is_indirect()? {
                            let id = kid.as_indirect()?;
                            if !visited.insert(id) {
                                return Err(EngineError::CorruptedPageLabels);
                            }
                        }
                        stack.push((kid, depth + 1));
                    }
                }
            }
        }

        Ok(())
    }

    /// Whether the document's catalog defines page labels (/PageLabels).
    fn has_page_labels(&self) -> Result<bool, EngineError> {
        let catalog = self.doc.catalog()?;
        match catalog.get_dict("PageLabels")? {
            Some(obj) => Ok(!obj.is_null()?),
            None => Ok(false),
        }
    }

    /// When inserting or moving pages (especially before the first page), MuPDF creates a
    /// `/PageLabels` entry in documents that had none. If the document originally had no page
    /// labels, strip any newly added `/PageLabels` to preserve that state.
    fn strip_unwanted_page_labels(&mut self, had_page_labels: bool) -> Result<(), EngineError> {
        if !had_page_labels && self.has_page_labels()? {
            let mut catalog = self.doc.catalog()?;
            catalog.dict_delete("PageLabels")?;
        }
        Ok(())
    }

    /// Whether the document is signed: its form says signatures exist (`/SigFlags` bit 1), or a
    /// signature field has a value. Saving must then append, to keep the signatures valid.
    pub fn is_signed(&self) -> bool {
        (|| -> Result<bool, mupdf::Error> {
            let Some(form) = self.doc.catalog()?.get_dict("AcroForm")? else {
                return Ok(false);
            };
            if let Some(flags) = form.get_dict("SigFlags")?
                && flags.as_int()? & 1 != 0
            {
                return Ok(true);
            }
            let Some(fields) = form.get_dict("Fields")? else {
                return Ok(false);
            };
            // Breadth first through the field tree, bounded like the other walks here.
            let mut queue = vec![fields];
            let mut seen = 0;
            while let Some(list) = queue.pop() {
                for index in 0..list.len()? {
                    seen += 1;
                    if seen > MAX_FORM_FIELDS {
                        return Ok(false);
                    }
                    let Some(field) = list.get_array(index as i32)? else {
                        continue;
                    };
                    let is_signature = field
                        .get_dict("FT")?
                        .is_some_and(|kind| kind.as_name().is_ok_and(|name| name == b"Sig"));
                    if is_signature && field.get_dict("V")?.is_some() {
                        return Ok(true);
                    }
                    if let Some(kids) = field.get_dict("Kids")? {
                        queue.push(kids);
                    }
                }
            }
            Ok(false)
        })()
        .unwrap_or(false)
    }

    /// Writes the open document to `out`, as `write_limited`. Every write of it goes through here
    /// or `write_open_unencrypted`, so that it is opened again before it changes (`stale`).
    fn write_open(
        &self,
        out: &mut impl Write,
        options: PdfWriteOptions,
    ) -> Result<u64, EngineError> {
        self.stale.set(true);
        write_limited(&self.doc, out, options)
    }

    /// Whether the document is to be opened again before the next edit (`stale`). Says so once:
    /// one that cannot be opened again, without its password, is edited as it is.
    pub fn reopen_first(&self) -> bool {
        self.stale.get() && !self.asked.replace(true)
    }

    /// How many object numbers the document has.
    pub fn object_count(&self) -> Option<u32> {
        self.doc.count_objects().ok()
    }

    /// Whether the document is to be opened again before the next edit, without saying so once.
    pub fn is_stale(&self) -> bool {
        self.stale.get()
    }

    /// An edit was tried; `made` tells whether it worked, `objects` how many object numbers there
    /// were before, and `stale` whether the document was to be opened again then.
    ///
    /// One that failed leaves the document as it was, but for the numbers it used up: they would
    /// not be in the file opened anew. One that worked may have written the document itself, as
    /// applying redactions does when it has layers. That is a part of the edit, and happens again
    /// at the same place when the document is opened again with its edits: it is no reason to,
    /// and would be one each time.
    pub fn edit_tried(&mut self, objects: Option<u32>, stale: bool, made: bool) {
        let used_up = !made && self.object_count() != objects;
        self.edited |= made || used_up;
        if made {
            self.stale.set(stale);
        } else if used_up {
            self.stale.set(true);
        }
    }

    /// The next edit names these objects by their numbers: where they are, kept with the edit
    /// (`edit_made`) when the document could not be opened again before it. `Some(None)` when that
    /// cannot be told.
    pub(crate) fn about_to_name(&self, names: &BTreeSet<u32>) -> Option<Option<Named>> {
        (self.stale.get() && !names.is_empty())
            .then(|| self.known_numbers().ok())
            .map(|known| known.map(|known| Named::of(&known, names)))
    }

    /// An edit was made, which named objects as `about_to_name` said before it.
    pub(crate) fn edit_made(&mut self, named: Option<Option<Named>>) {
        if let Some(named) = named {
            self.named.push((self.edits, named));
        }
        self.edits += 1;
    }

    /// Whether the edit `index`, made on this document, names the same objects when it is made
    /// next on `again`: this document opened anew, with the edits before that one (#1031).
    pub fn names_the_same(&self, index: usize, again: &Self) -> Result<bool, EngineError> {
        let Ok(at) = self.named.binary_search_by_key(&index, |(edit, _)| *edit) else {
            return Ok(true);
        };
        let known = again.known_numbers()?;
        Ok(matches!(&self.named[at].1, Some(named) if named.same_in(&known)))
    }

    /// The file this was just written to is the one it is opened from now. If it could not be
    /// opened again before, that is worth another try.
    pub fn rebased(&mut self) {
        self.edited = false;
        self.edits = 0;
        self.named.clear();
        self.asked.set(false);
        self.forget_removed();
    }

    /// Whether the document is the file it was opened from, which nothing can be appended to
    /// without opening it again: saved, it is that file as it is.
    pub fn is_its_file(&self) -> bool {
        !self.edited && self.stale.get() && self.is_signed()
    }

    /// As `write_open`, for an unencrypted copy (`write_unencrypted_copy`).
    fn write_open_unencrypted(
        &self,
        out: &mut impl Write,
        options: PdfWriteOptions,
    ) -> Result<u64, EngineError> {
        self.stale.set(true);
        write_unencrypted_copy(&self.doc, out, options)
    }

    /// Takes over from `before`, the same document with the same edits opened earlier, what its
    /// file does not have: the text recognised on its pages (B2-10) and the layers that are shown
    /// (B5-05). Gives false, and takes nothing, when what the app knows by its number (pages,
    /// annotations, fields, bookmarks) does not have the same one.
    pub fn take_view(&mut self, before: &mut Self) -> Result<bool, EngineError> {
        if self.known_numbers()? != before.known_numbers()? {
            return Ok(false);
        }
        self.show_layers_of(before)?;
        self.take_recognised(before);
        self.redaction_groups = std::mem::take(&mut before.redaction_groups);
        Ok(true)
    }

    /// The object numbers of the pages with what is on them, of the form's fields and of the
    /// bookmarks, in order.
    fn known_numbers(&self) -> Result<Vec<i32>, EngineError> {
        let mut numbers = Vec::new();
        let mut list = |array: Option<PdfObject>| -> Result<(), EngineError> {
            let Some(array) = array.filter(|array| array.is_array().unwrap_or(false)) else {
                numbers.push(0);
                return Ok(());
            };
            let len = array.len()?;
            // Negative: not to be taken for the number of an object.
            numbers.push(-i32::try_from(len).unwrap_or(i32::MAX) - 1);
            for index in 0..len {
                let item = array.get_array(i32::try_from(index).unwrap_or(i32::MAX))?;
                let number = item.and_then(|item| item.as_indirect().ok());
                numbers.push(number.unwrap_or(0));
            }
            Ok(())
        };
        let mut pages = Vec::new();
        for index in 0..self.page_count()? {
            let page = self
                .doc
                .find_page(i32::try_from(index).unwrap_or(i32::MAX))?;
            pages.push(page.as_indirect()?);
            list(page.get_dict("Annots")?)?;
        }
        let form = self.doc.catalog()?.get_dict("AcroForm")?;
        list(form.and_then(|form| form.get_dict("Fields").ok().flatten()))?;
        numbers.extend(pages);
        let outline = self.outline(MAX_OUTLINE_ITEMS as usize, MAX_OUTLINE_DEPTH)?;
        let bookmarks = outline.entries.iter();
        numbers.extend(bookmarks.map(|entry| i32::try_from(entry.id.0).unwrap_or(0)));
        Ok(numbers)
    }

    /// Writes the document, with its edits, to `out` (ADR 0013): appended to the original for a
    /// signed document, so its signatures stay valid; otherwise rewritten without its unused
    /// objects, so that removed content is really gone. An encrypted document stays encrypted
    /// as it was. Returns the bytes written and whether they were appended; stops with
    /// `Write(FileTooLarge)` beyond `MAX_DOCUMENT_BYTES`.
    ///
    /// A signed document that was written since it was opened, whether that worked or not, is to
    /// be opened again first (`AlreadyWritten`), and nothing is written.
    pub fn save(&self, out: &mut impl Write) -> Result<(u64, bool), EngineError> {
        self.save_checked(out)
            .map(|written| (written.bytes, written.incremental))
    }

    /// As [`save`](Self::save), and when redactions were applied since the document was last
    /// saved, the bytes are read again before they go to `out`: whether any text is left in a
    /// redacted area, or any removed words in the document's text (B2-20, ADR 0016).
    pub fn save_checked(&self, out: &mut impl Write) -> Result<Written, EngineError> {
        // Asked first: MuPDF may have repaired it while writing it, and then it would be
        // rewritten whole, without its signatures, or refused as damaged.
        if self.stale.get() && self.is_signed() {
            return Err(EngineError::AlreadyWritten);
        }
        let incremental = self.before_save()?;
        let mut options = PdfWriteOptions::default();
        if incremental {
            options.set_incremental(true);
        } else {
            options.set_garbage(true);
        }
        if self.removed.is_empty() {
            return Ok(Written {
                bytes: self.write_open(out, options)?,
                incremental,
                redaction: None,
            });
        }
        let mut written = Vec::new();
        self.write_open(&mut written, options)?;
        let check = self.check_removed(&written)?;
        out.write_all(&written).map_err(EngineError::Write)?;
        Ok(Written {
            bytes: written.len() as u64,
            incremental,
            redaction: Some(check),
        })
    }

    /// Writes a merged document whole without `/Info` or XMP `/Metadata` (B5-03, ADR 0032).
    /// When `identifier` is `Some`, writes a fresh `/Info` dictionary containing only the app's
    /// document identifier (ADR 0010).
    pub fn write_merged(
        &mut self,
        identifier: Option<&[u8; 16]>,
        out: &mut impl Write,
    ) -> Result<u64, EngineError> {
        let mut trailer = self.doc.trailer()?;
        trailer.dict_delete("Info")?;
        let mut catalog = self.doc.catalog()?;
        catalog.dict_delete("Info")?;
        crate::privacy::walk_objects(&self.doc, |dict| {
            dict.dict_delete("Metadata")?;
            Ok(())
        })?;
        if let Some(id) = identifier {
            let mut info = self.doc.new_dict()?;
            info.dict_put(
                identifier::IDENTIFIER_KEY,
                self.doc.new_string(&identifier::hex(id))?,
            )?;
            let info = self.doc.add_object(&info)?;
            self.doc.trailer()?.dict_put("Info", info)?;
        }
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        options.set_encryption(Encryption::None);
        self.write_open(out, options)
    }

    /// Whether the document is encrypted (MVP-16), with a password or only with permissions.
    pub fn is_encrypted(&self) -> bool {
        self.doc
            .trailer()
            .ok()
            .and_then(|trailer| trailer.get_dict("Encrypt").ok().flatten())
            .is_some()
    }

    /// Writes to `out` a copy of the document, edits included, without its metadata, and with
    /// `id` as its identifier (B2-03, [`crate::privacy::strip`]). The copy is rewritten whole,
    /// without the objects nothing uses any more, so none of the metadata is left in the file.
    ///
    /// The open document is not touched: it is saved into memory and opened again, and that
    /// second document is the one cleaned. An encrypted document is refused: the worker keeps no
    /// password, so its copy could not be encrypted again, and an unencrypted copy would drop
    /// what its author asked for.
    pub fn privacy_copy(&self, id: &[u8; 16], out: &mut impl Write) -> Result<u64, EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open(&mut bytes, options)?;
        let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        drop(bytes);
        let copy = MuPdfDocument::try_from(copy)?;
        crate::privacy::strip(&copy, id)?;
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        write_limited(&copy, out, options)
    }

    /// Writes to `out` a copy of the document, edits included, sanitized according to `options`
    /// and with `id` as its identifier (B3-15). The copy is rewritten whole with garbage collection.
    /// The open document is not changed.
    /// Refused for an encrypted document and for a signed one.
    pub fn sanitized_copy(
        &self,
        id: &[u8; 16],
        options: SanitizeOptions,
        out: &mut impl Write,
    ) -> Result<(u64, SanitizeReport), EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        self.before_rewrite()?;
        self.stale.set(true);
        let mut copy = collected_copy(&self.doc)?;
        let mut report = sanitize::remove_structures(&mut copy, id, options)?;
        // What the first phase cut off is no longer used: saved again with garbage collection it
        // is gone, so the last pass sees, and counts, only what the copy still has.
        let copy = collected_copy(&copy)?;
        sanitize::clean_remaining(&copy, options, &mut report)?;

        let check = crate::scan::scan(copy.catalog()?, ScanBudget::default());
        if !check.scan_complete {
            return Err(EngineError::TooComplex);
        }
        if sanitize::check_failed(&check, options) {
            return Err(EngineError::SanitizeCheckFailed);
        }

        let mut write_options = PdfWriteOptions::default();
        write_options.set_garbage(true);
        let written = write_limited(&copy, out, write_options)?;
        Ok((written, report))
    }
}

/// `doc` saved into memory with garbage collection and opened again: a separate document without
/// the objects nothing uses.
fn collected_copy(doc: &MuPdfDocument) -> Result<MuPdfDocument, EngineError> {
    let mut write_options = PdfWriteOptions::default();
    write_options.set_garbage(true);
    let mut bytes = Vec::new();
    write_limited(doc, &mut bytes, write_options)?;
    let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
    Ok(MuPdfDocument::try_from(copy)?)
}

impl PdfDocument {
    /// Writes to `out` a copy of the document, edits included, encrypted with AES-256 (B2-15,
    /// docs/architecture/encrypt-copy.md): `open_password` opens it (none: anyone can), and
    /// `owner_password` lifts `restrictions`. The open document is not touched.
    ///
    /// The open document is not touched: writing with new encryption gives the document an
    /// `/Encrypt` of its own (and every save after that would be encrypted), so it is saved into
    /// memory and opened again, and that second document is the one written encrypted. A signed
    /// document is refused: its signatures would not hold. So is an encrypted one, as for the
    /// privacy export: the worker keeps no password, and a copy with other settings would drop
    /// what its author asked for. Reading it aloud (accessibility) stays allowed whatever is
    /// restricted.
    pub fn encrypted_copy(
        &self,
        open_password: Option<&str>,
        owner_password: &str,
        restrictions: Restrictions,
        out: &mut impl Write,
    ) -> Result<u64, EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        // The binding copies a password into a buffer of 128 bytes and panics if it does not fit.
        for password in open_password.into_iter().chain([owner_password]) {
            if password.is_empty()
                || password.len() > MAX_NEW_PASSWORD_BYTES as usize
                || password.contains('\0')
            {
                return Err(EngineError::InvalidEdit("not a password a copy can have"));
            }
        }
        let mut plain = PdfWriteOptions::default();
        plain.set_garbage(true);
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open(&mut bytes, plain)?;
        let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        drop(bytes);
        let copy = MuPdfDocument::try_from(copy)?;
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        options.set_encryption(Encryption::Aes256);
        options.set_permissions(permissions_of(restrictions));
        options.set_owner_password(owner_password);
        options.set_user_password(open_password.unwrap_or(""));
        write_limited(&copy, out, options)
    }

    /// Writes to `out` a copy of the document, edits included, without encryption or restrictions
    /// (B6-01, docs/architecture/decrypt-copy.md): `password` must authenticate against the
    /// document. If the document has any restrictions in `/P`, `password` must be its owner
    /// password. The open document is not touched.
    ///
    /// The open document is not touched: writing with `Encryption::None` would strip the trailer's
    /// `/Encrypt` on the open document itself (and every future save would become unencrypted), so
    /// it is saved into memory with `Encryption::Keep` and opened again, and that second document
    /// is written with `Encryption::None`. A signed document is refused: its signatures would not
    /// hold. An unencrypted document is refused: only an encrypted document has a copy without its
    /// password.
    pub fn decrypted_copy(&self, password: &str, out: &mut impl Write) -> Result<u64, EngineError> {
        if !self.is_encrypted() {
            return Err(EngineError::InvalidEdit(
                "only an encrypted document has a copy without its password",
            ));
        }
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        if password.is_empty()
            || password.len() > MAX_PASSWORD_BYTES as usize
            || password.contains('\0')
        {
            return Err(EngineError::InvalidEdit("not a password a copy can have"));
        }

        let mut keep = PdfWriteOptions::default();
        keep.set_garbage(true);
        keep.set_encryption(Encryption::Keep);
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open(&mut bytes, keep)?;

        let mut copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        if !copy.authenticate(password)? {
            return Err(EngineError::WrongPassword);
        }

        if self.file_permissions() != DocumentPermissions::ALL
            && !owner_password::is_owner_password(&bytes, password)
        {
            return Err(EngineError::NotAllowed(
                "owner password is required to decrypt a restricted document",
            ));
        }

        let copy_doc = MuPdfDocument::try_from(copy)?;
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        options.set_encryption(Encryption::None);
        write_limited(&copy_doc, out, options)
    }
}

/// What saving wrote (see [`PdfDocument::save_checked`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    pub bytes: u64,
    /// Appended to the original, for a signed document.
    pub incremental: bool,
    /// What reading the bytes again found, when redactions were applied since the last save.
    pub redaction: Option<ipc_contract::types::RedactionCheck>,
}

/// What a compressed copy came to (B3-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompressedCopy {
    /// The bytes written.
    pub bytes: u64,
    /// What the copy would have measured with its pictures as they were.
    pub before: u64,
    pub report: compress::Report,
}

impl PdfDocument {
    /// Writes to `out` a copy of the document, edits included, whose pictures are encoded again
    /// at `quality` and shrunk to `max_side` pixels on their longer side (B3-01,
    /// docs/architecture/compress-images.md, [`compress::recompress`]). The open document is not
    /// touched: it is saved into memory and opened again, and that second document is the one
    /// whose pictures change. The copy is rewritten whole and its streams compressed, so what
    /// nothing uses is gone. An encrypted document is refused, as for the privacy export; so is a
    /// signed one: a copy that changed is no longer what the signature covers.
    pub fn compressed_copy(
        &self,
        quality: ImageQuality,
        max_side: Option<u32>,
        out: &mut impl Write,
    ) -> Result<CompressedCopy, EngineError> {
        self.compressed_copy_within(quality, max_side, compress::BUDGET, out)
    }

    /// As [`compressed_copy`](Self::compressed_copy), with the time the pictures may take (the
    /// fuzz target gives it a short one).
    pub fn compressed_copy_within(
        &self,
        quality: ImageQuality,
        max_side: Option<u32>,
        budget: std::time::Duration,
        out: &mut impl Write,
    ) -> Result<CompressedCopy, EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        let plain = || {
            let mut options = PdfWriteOptions::default();
            options.set_garbage(true);
            options.set_compress(true);
            options.set_compress_images(true);
            options.set_compress_fonts(true);
            options
        };
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        let before = self.write_open(&mut bytes, plain())?;
        let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        drop(bytes);
        let copy = MuPdfDocument::try_from(copy)?;
        let report = compress::recompress(
            &copy,
            compress::Options {
                quality,
                max_side,
                budget,
            },
        )?;
        let bytes = write_limited(&copy, out, plain())?;
        Ok(CompressedCopy {
            bytes,
            before,
            report,
        })
    }

    /// Writes to `out` a copy of the document, edits included, whose pictures carry nothing but
    /// themselves (B3-04, [`crate::exif`]): what a camera or a program wrote into a JPEG (EXIF,
    /// XMP, IPTC, comments, thumbnails) is taken out without encoding the picture again, and a
    /// picture's own XMP and private data go. The copy is rewritten whole, without the objects
    /// nothing uses any more. The open document is not touched.
    ///
    /// Refused for an encrypted document (as the privacy export: the worker keeps no password),
    /// for a signed one (its signatures would not hold), and with `PictureNotCleaned` when a
    /// picture is stored in a way this cannot take its metadata out of.
    pub fn exif_clean_copy(&self, out: &mut impl Write) -> Result<ExifCleanCopy, EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        if self.is_signed() {
            return Err(EngineError::Signed);
        }
        let plain = || {
            let mut options = PdfWriteOptions::default();
            options.set_garbage(true);
            options
        };
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open(&mut bytes, plain())?;
        let copy = Document::from_bytes(&bytes, "application/pdf").map_err(open_error)?;
        drop(bytes);
        let mut copy = MuPdfDocument::try_from(copy)?;
        let report = crate::exif::clean_pictures(&mut copy)?;
        let bytes = write_limited(&copy, out, plain())?;
        Ok(ExifCleanCopy {
            bytes,
            pictures: report.pictures,
            cleaned: report.cleaned,
        })
    }
}

/// What a copy without the pictures' metadata came to (B3-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExifCleanCopy {
    /// The bytes written.
    pub bytes: u64,
    /// The pictures of the document, and its other JPEG streams.
    pub pictures: u32,
    /// Those that had something taken out.
    pub cleaned: u32,
}

/// What the readers of a copy may do: everything but what `restrictions` take away, and always
/// reading it aloud.
fn permissions_of(restrictions: Restrictions) -> Permission {
    let mut allowed = Permission::all();
    if restrictions.print {
        allowed.remove(Permission::PRINT | Permission::PRINT_HQ);
    }
    if restrictions.copy {
        allowed.remove(Permission::COPY);
    }
    if restrictions.modify {
        allowed.remove(
            Permission::MODIFY | Permission::ANNOTATE | Permission::FORM | Permission::ASSEMBLE,
        );
    }
    allowed
}

impl PdfDocument {
    /// Writes the pages `pages` (0-based, no repeats) of this document to `out` as a document of
    /// their own (B2-06), in the order they have in the document. The open document is not
    /// touched: it is saved into memory and opened again, and that second document loses the
    /// other pages as any document does (see `delete_pages`: what only they had goes too, and
    /// what pointed to them points nowhere). What the kept pages have, their annotations,
    /// links and form fields included, stays as it is, and so does what belongs to the document
    /// as a whole.
    ///
    /// An encrypted document is refused, as for the privacy export: the worker keeps no
    /// password, so the copy could not be encrypted again, and an unencrypted one would drop what
    /// its author asked for.
    pub fn pages_copy(&self, pages: &[u32], out: &mut impl Write) -> Result<u64, EngineError> {
        if self.is_encrypted() {
            return Err(EngineError::EncryptedCopy);
        }
        if pages.is_empty() {
            return Err(EngineError::InvalidEdit("no pages to copy"));
        }
        let count = self.page_count()?;
        let mut seen = HashSet::new();
        for &page in pages {
            if page >= count {
                return Err(EngineError::PageOutOfRange(page));
            }
            if !seen.insert(page) {
                return Err(EngineError::InvalidEdit("a page appears twice"));
            }
        }
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        let mut bytes = Vec::new();
        self.before_rewrite()?;
        self.write_open(&mut bytes, options)?;
        let mut copy = PdfDocument::from_bytes(&bytes)?;
        drop(bytes);
        let keep: HashSet<u32> = pages.iter().copied().collect();
        let others: Vec<u32> = (0..count).filter(|page| !keep.contains(page)).collect();
        if !others.is_empty() {
            copy.delete_pages(&others)?;
        }
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        write_limited(&copy.doc, out, options)
    }
}

/// What `PdfDocument::prepare_source` made of a PDF whose pages the user wants in another
/// document (B2-06).
#[derive(Debug)]
pub struct PreparedSource {
    /// The PDF as MuPDF writes it, plain: not encrypted, so that it can be opened again whenever
    /// the edit that uses it is made again, without a password.
    pub bytes: Vec<u8>,
    pub pages: u32,
    /// The active content the PDF has (MVP-11). None of it comes along with the pages.
    pub security: SecurityReport,
    /// Whether the source PDF defines any layers (`/OCProperties /OCGs`) (#703).
    pub has_layers: bool,
    /// Text boxes found in the source file to recreate (B3-23, ADR 0019).
    pub text_boxes: Vec<SourceTextBox>,
}

/// What `PdfDocument::prepare_merge_source` made of a PDF for multi-file merge (B5-03, ADR 0032).
#[derive(Debug)]
pub struct PreparedMergeSource {
    pub source: PreparedSource,
    pub outline: DocumentOutline,
    pub encrypted: bool,
    pub signed: bool,
    pub has_identifier: bool,
}

impl PdfDocument {
    /// Opens `bytes`, a PDF the user chose to take pages from (with `password`, if it is
    /// encrypted), and makes the plain copy of it that its pages are later taken from (B2-06):
    /// written again by MuPDF, so that what is left is a clean file, and not encrypted, so that
    /// no password has to be kept. It is at most `MAX_SOURCE_BYTES` long.
    ///
    /// The author of an encrypted file may forbid taking pages out of it (`/P` bit 5, which is
    /// what Acrobat calls extracting pages): then nothing is made.
    pub fn prepare_source(
        bytes: &[u8],
        password: Option<&str>,
    ) -> Result<PreparedSource, EngineError> {
        Self::prepare_source_inner(bytes, password, false).map(|prepared| prepared.source)
    }

    /// As [`prepare_source`](Self::prepare_source), plus the source's outline and whether it was
    /// encrypted, signed, or marked with a document identifier (B5-03, ADR 0032).
    pub fn prepare_merge_source(
        bytes: &[u8],
        password: Option<&str>,
    ) -> Result<PreparedMergeSource, EngineError> {
        Self::prepare_source_inner(bytes, password, true)
    }

    fn prepare_source_inner(
        bytes: &[u8],
        password: Option<&str>,
        read_outline: bool,
    ) -> Result<PreparedMergeSource, EngineError> {
        let source = PdfDocument::open(bytes, password)?;
        // Read whole first, for what is counted below to be what is written (#958).
        source
            .before_rewrite()
            .map_err(|_| EngineError::InvalidSource("damaged"))?;
        let pages = source.page_count()?;
        if pages == 0 {
            return Err(EngineError::InvalidEdit("the file has no pages"));
        }
        if pages > MAX_PAGE_COUNT {
            return Err(EngineError::TooManyPages);
        }
        if !source.permissions().copy {
            return Err(EngineError::NotAllowed("taking pages out of the file"));
        }
        let encrypted = source.is_encrypted();
        let signed = source.is_signed();
        let has_identifier = source.identifier().is_some();
        let security = source.active_content(ScanBudget::default());
        let mut options = PdfWriteOptions::default();
        options.set_garbage(true);
        // Whatever the file had (the default of MuPDF's writer keeps it).
        options.set_encryption(Encryption::None);
        let mut plain = Vec::new();
        write_at_most(&source.doc, &mut plain, options, MAX_SOURCE_BYTES as u64)?;
        let plain_doc = PdfDocument::from_bytes(&plain)?;
        let has_layers = plain_doc.has_layers();
        let text_boxes = merge_annotations::extract_source_text_boxes(&plain_doc)?;
        let outline = if read_outline {
            plain_doc.outline(MAX_OUTLINE_ITEMS as usize, MAX_OUTLINE_DEPTH)?
        } else {
            DocumentOutline::default()
        };
        Ok(PreparedMergeSource {
            source: PreparedSource {
                bytes: plain,
                pages,
                security,
                has_layers,
                text_boxes,
            },
            outline,
            encrypted,
            signed,
            has_identifier,
        })
    }

    /// Puts the pages of `source` (a plain PDF, as `prepare_source` made it) into the document
    /// from index `at` on (the page count: after the last page), in their order (B2-06).
    ///
    /// Only what is on the pages comes along (their content and what it uses): MuPDF takes a
    /// page over without its annotations, links and form fields, and nothing that belongs to the
    /// source as a whole (its `/OpenAction`, scripts, outline, embedded files). What a page
    /// does by itself (its `/AA`) is not taken either: see docs/architecture/merge.md. If it
    /// fails, the document is as it was.
    pub fn insert_pages(
        &mut self,
        at: u32,
        source: &[u8],
        text_boxes: &[InsertedTextBox],
    ) -> Result<(), EngineError> {
        let count = self.page_count()?;
        if at > count {
            return Err(EngineError::PageOutOfRange(at));
        }
        self.check_page_tree_parents()?;
        self.check_page_labels()?;
        let had_page_labels = self.has_page_labels()?;
        let source_doc = PdfDocument::from_bytes(source)?;
        let inserted = source_doc.page_count()?;
        if inserted == 0 {
            return Err(EngineError::InvalidEdit("the source has no pages"));
        }
        if count.saturating_add(inserted) > MAX_PAGE_COUNT {
            return Err(EngineError::TooManyPages);
        }
        source_doc.check_page_tree_parents()?;
        let annotations = merge_annotations::extract_source_annotations(&source_doc)?;
        let target = if at == count {
            InsertPosition::Append
        } else {
            InsertPosition::Before(at as usize)
        };
        // Whatever the graft makes is numbered from here on.
        let first_new = self.doc.count_objects()?;
        self.doc.insert_pdf(
            &source_doc.doc,
            InsertPdfOptions {
                source_pages: PageSelection::All,
                target,
                ..InsertPdfOptions::default()
            },
        )?;
        self.clear_text_cache();
        crate::scrub::scrub_pages(&self.doc, at, inserted, first_new)?;
        merge_annotations::recreate_annotations(self, at, &annotations, text_boxes)?;
        self.strip_unwanted_page_labels(had_page_labels)?;
        Ok(())
    }

    /// Replaces the `count` pages starting from index `first` with pages `from..=to` of `source`.
    ///
    /// The implementation first inserts all pages of `source` at index `first`, and then deletes
    /// the source pages outside `from..=to` as well as the replaced original pages (B6-05, #590).
    pub fn replace_pages(
        &mut self,
        first: u32,
        count: u32,
        source: &[u8],
        text_boxes: &[InsertedTextBox],
        from: u32,
        to: u32,
    ) -> Result<(), EngineError> {
        if count == 0 {
            return Err(EngineError::InvalidEdit("cannot replace zero pages"));
        }
        let total_pages = self.page_count()?;
        if first.saturating_add(count) > total_pages {
            return Err(EngineError::PageOutOfRange(first.saturating_add(count)));
        }
        let source_doc = PdfDocument::from_bytes(source)?;
        let s = source_doc.page_count()?;
        if s == 0 {
            return Err(EngineError::InvalidEdit("the source has no pages"));
        }
        if from > to || to >= s {
            return Err(EngineError::PageOutOfRange(to));
        }

        self.insert_pages(first, source, text_boxes)?;

        let mut gone = Vec::new();
        for i in 0..s {
            if i < from || i > to {
                gone.push(first + i);
            }
        }
        for j in 0..count {
            gone.push(first + s + j);
        }
        self.delete_pages(&gone)?;
        Ok(())
    }
}

/// Writes `doc` to `out` with `options`, stopping with `Write(FileTooLarge)` beyond
/// `MAX_DOCUMENT_BYTES`; returns the bytes written.
fn write_limited(
    doc: &MuPdfDocument,
    out: &mut impl Write,
    options: PdfWriteOptions,
) -> Result<u64, EngineError> {
    write_at_most(doc, out, options, MAX_DOCUMENT_BYTES)
}

/// Writes an unencrypted copy of `doc` to `out` with `options` (`Encryption::None`), preserving
/// `doc`'s trailer `/Encrypt` entry so `doc` itself stays encrypted on subsequent saves.
///
/// MuPDF's `do_pdf_save_document` deletes `/Encrypt` from `doc`'s trailer in place when
/// `do_encrypt == PDF_ENCRYPT_NONE` while keeping `doc->crypt`; without restoring `/Encrypt`,
/// a later `Encryption::Keep` save would encrypt streams using `doc->crypt` without writing
/// `/Encrypt` in the trailer.
fn write_unencrypted_copy(
    doc: &MuPdfDocument,
    out: &mut impl Write,
    mut options: PdfWriteOptions,
) -> Result<u64, EngineError> {
    options.set_encryption(Encryption::None);
    let mut trailer = doc.trailer()?;
    let saved_encrypt = trailer.get_dict("Encrypt")?;
    let result = write_limited(doc, out, options);
    if let Some(encrypt) = saved_encrypt {
        let restore = trailer.dict_put("Encrypt", encrypt);
        let written = result?;
        restore?;
        return Ok(written);
    }
    result
}

/// As [`write_limited`], with `limit` bytes the most.
fn write_at_most(
    doc: &MuPdfDocument,
    out: &mut impl Write,
    options: PdfWriteOptions,
    limit: u64,
) -> Result<u64, EngineError> {
    let mut limited = Limited { out, left: limit };
    match doc.write_to_with_options(&mut limited, options) {
        Ok(bytes) => Ok(bytes),
        Err(mupdf::Error::Io(error)) => Err(EngineError::Write(error)),
        Err(error) => Err(EngineError::MuPdf(error)),
    }
}

/// Passes writes through until `left` bytes have gone, then fails with `FileTooLarge`.
struct Limited<'a, W> {
    out: &'a mut W,
    left: u64,
}

impl<W: Write> Write for Limited<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() as u64 > self.left {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        let written = self.out.write(buf)?;
        self.left -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// The permissions in `/P` (ISO 32000-2, table 22; bit n counts from 1). Revision 2 of the
/// standard security handler has no high-quality bit: whoever may print, prints at full quality.
fn permissions_from(p: i32, revision: Option<i32>) -> DocumentPermissions {
    let allows = |bit: u32| p & (1 << (bit - 1)) != 0;
    let print = allows(3);
    let before_revision_3 = revision.is_some_and(|r| r < 3);
    DocumentPermissions {
        copy: allows(5),
        print,
        print_high_quality: print && (before_revision_3 || allows(12)),
        modify: allows(4),
        // Revision 2 has no assembly bit (bit 11 is reserved, and set): modifying covers it.
        assemble: if before_revision_3 {
            allows(4)
        } else {
            allows(11)
        },
        annotate: allows(6),
        // Bit 6 covers annotating and filling in forms; bit 9 (revision 3 and later; reserved, and
        // set, before) only the latter.
        fill_forms: if before_revision_3 {
            allows(6)
        } else {
            allows(9) || allows(6)
        },
    }
}

/// MuPDF refuses, while opening the file, a security handler other than the standard password
/// one (certificate encryption, `/Adobe.PubSec`) and encryption versions it does not know. Such
/// a document is not broken: it is encrypted in a way the app cannot open.
fn open_error(error: mupdf::Error) -> EngineError {
    let message = error.to_string();
    if message.contains("encryption handler") || message.contains("encryption version") {
        EngineError::UnsupportedEncryption
    } else {
        EngineError::MuPdf(error)
    }
}

pub(crate) fn contract_quad(quad: mupdf::Quad) -> Quad {
    let point = |p: mupdf::Point| Point { x: p.x, y: p.y };
    Quad {
        ul: point(quad.ul),
        ur: point(quad.ur),
        ll: point(quad.ll),
        lr: point(quad.lr),
    }
}

/// A PDF text string as UTF-8, or nothing if the value is missing or not a string.
fn text(value: Result<Option<PdfObject>, mupdf::Error>) -> Option<String> {
    let value = value.ok()??;
    if !value.is_string().ok()? {
        return None;
    }
    value.as_string().ok()
}

/// The file an action refers to (/F as a string, or a file specification with /UF or /F).
/// A URI string (see [`uri_string`]), or nothing if the value is missing or not a string.
fn uri_text(value: Result<Option<PdfObject>, mupdf::Error>) -> Option<String> {
    uri_string(&value.ok()??)
}

/// A URI string. PDF says it is ASCII, but IRIs are commonly stored as raw UTF-8, which the
/// PDFDocEncoding of ordinary text strings would garble (and so hide a look-alike host name).
/// UTF-16 with a byte order mark and valid UTF-8 are decoded as such; other bytes one to one.
pub(crate) fn uri_string(value: &PdfObject) -> Option<String> {
    if !value.is_string().ok()? {
        return None;
    }
    let bytes = value.as_bytes().ok()?;
    Some(match bytes.as_slice() {
        [0xfe, 0xff, rest @ ..] => {
            let units: Vec<u16> = rest
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_be_bytes(*pair))
                .collect();
            String::from_utf16_lossy(&units)
        }
        raw => match std::str::from_utf8(raw) {
            Ok(utf8) => utf8.to_owned(),
            Err(_) => raw.iter().map(|&byte| char::from(byte)).collect(),
        },
    })
}

fn file_name(action: &PdfObject) -> Option<String> {
    let spec = action.get_dict("F").ok()??;
    if spec.is_dict().ok()? {
        return text(spec.get_dict("UF")).or_else(|| text(spec.get_dict("F")));
    }
    text(Ok(Some(spec)))
}

/// Percent-encodes a destination name for MuPDF's `#nameddest=` link syntax.
fn percent_encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::{
        AnnotationId, AnnotationKind, AnnotationSummaryKind, FieldId, FieldKind, FieldOption,
        FormField, HighlightColor, HighlightMark, InkColor, InkWidth, LineEnds, PageAnnotation,
        Rect, Shape, StampName, SymbolKind, TextMarkKind,
    };

    use super::*;

    /// Builds a PDF with a correct xref table from object bodies (object n = body n-1).
    pub(super) fn build_pdf(objects: &[&str]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offsets = Vec::new();
        for (index, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", index + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
        );
        for offset in offsets {
            out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn stream(content: &str) -> String {
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        )
    }

    /// Two Letter pages. Page 1: black square at (100,100)-(300,300) and Helvetica text near the top.
    fn two_page_pdf() -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R /Resources << /Font << /F1 7 0 R >> >> >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R >>",
            &stream("0 0 0 rg 100 100 200 200 re f\nBT /F1 36 Tf 72 700 Td (Hello MuPDF) Tj ET"),
            &stream(""),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        ])
    }

    /// A PDF whose outline is given as (title, depth, target page) in reading order; object
    /// numbers: 1 catalog, 2 pages, 3..3+pages page objects, then the outline root and items.
    pub(super) fn outline_pdf(pages: usize, items: &[(&str, u16, Option<usize>)]) -> Vec<u8> {
        let first_page = 3;
        let root = first_page + pages;
        let item_obj = |index: usize| root + 1 + index;
        let kids: Vec<String> = (0..pages)
            .map(|p| format!("{} 0 R", first_page + p))
            .collect();
        let mut objects = vec![
            format!("<< /Type /Catalog /Pages 2 0 R /Outlines {root} 0 R >>"),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            ),
        ];
        objects.extend(
            (0..pages)
                .map(|_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned()),
        );
        // Parent, first child, last child, previous and next sibling of every item.
        let parent = |index: usize| -> Option<usize> {
            (0..index)
                .rev()
                .find(|&before| items[before].1 < items[index].1)
        };
        let children = |of: Option<usize>| -> Vec<usize> {
            (0..items.len())
                .filter(|&index| parent(index) == of)
                .collect()
        };
        let top = children(None);
        objects.push(format!(
            "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>",
            item_obj(top[0]),
            item_obj(*top.last().unwrap()),
            items.len()
        ));
        for (index, (title, _, page)) in items.iter().enumerate() {
            let parent_obj = parent(index).map_or(root, item_obj);
            let siblings = children(parent(index));
            let at = siblings
                .iter()
                .position(|&sibling| sibling == index)
                .unwrap();
            let mut dict = format!("<< /Title {title} /Parent {parent_obj} 0 R");
            if at > 0 {
                dict += &format!(" /Prev {} 0 R", item_obj(siblings[at - 1]));
            }
            if at + 1 < siblings.len() {
                dict += &format!(" /Next {} 0 R", item_obj(siblings[at + 1]));
            }
            let kids = children(Some(index));
            if let (Some(first), Some(last)) = (kids.first(), kids.last()) {
                dict += &format!(
                    " /First {} 0 R /Last {} 0 R /Count {}",
                    item_obj(*first),
                    item_obj(*last),
                    kids.len()
                );
            }
            if let Some(page) = page {
                dict += &format!(" /Dest [{} 0 R /XYZ 0 792 0]", first_page + page);
            }
            objects.push(dict + " >>");
        }
        let refs: Vec<&str> = objects.iter().map(String::as_str).collect();
        build_pdf(&refs)
    }

    #[test]
    fn reads_a_three_level_outline_in_reading_order() {
        let pdf = outline_pdf(
            6,
            &[
                ("(Chapter 1)", 0, Some(0)),
                ("(Section 1.1)", 1, Some(1)),
                ("(Subsection 1.1.1)", 2, Some(2)),
                ("(Chapter 2)", 0, Some(3)),
                ("(Section 2.1)", 1, Some(4)),
                ("(Appendix)", 0, Some(5)),
            ],
        );
        let outline = PdfDocument::from_bytes(&pdf)
            .unwrap()
            .outline(100, 64)
            .unwrap();
        let flat: Vec<(&str, u16, OutlineTarget)> = outline
            .entries
            .iter()
            .map(|entry| (entry.title.as_str(), entry.depth, entry.target.clone()))
            .collect();
        assert_eq!(
            flat,
            [
                ("Chapter 1", 0, OutlineTarget::Page(0)),
                ("Section 1.1", 1, OutlineTarget::Page(1)),
                ("Subsection 1.1.1", 2, OutlineTarget::Page(2)),
                ("Chapter 2", 0, OutlineTarget::Page(3)),
                ("Section 2.1", 1, OutlineTarget::Page(4)),
                ("Appendix", 0, OutlineTarget::Page(5)),
            ]
        );
        assert!(!outline.truncated);
    }

    #[test]
    fn searches_the_text_layer() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let found = doc.search_page(0, "mupdf", false, 10).unwrap();
        assert!(found.has_text);
        assert_eq!(found.hits.len(), 1);
        // "Hello MuPDF" is drawn at y = 700 from the bottom: near the top of the page.
        let quad = found.hits[0].quads[0];
        assert!(quad.ul.y > 40.0 && quad.ll.y < 120.0, "{quad:?}");
        assert!(quad.ul.x > 150.0 && quad.ur.x < 400.0, "{quad:?}");

        assert!(
            doc.search_page(0, "mupdf", true, 10)
                .unwrap()
                .hits
                .is_empty()
        );
        assert_eq!(doc.search_page(0, "MuPDF", true, 10).unwrap().hits.len(), 1);
        let empty_page = doc.search_page(1, "mupdf", false, 10).unwrap();
        assert!(!empty_page.has_text && empty_page.hits.is_empty());
        assert!(matches!(
            doc.search_page(2, "x", false, 10),
            Err(EngineError::PageOutOfRange(2))
        ));
    }

    #[test]
    fn text_cache_hits_and_invalidates_on_edit() {
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        assert_eq!(doc.text_cache_len(), 0);

        // Page 6 (0-indexed, 7th page) contains "needle"
        let found = doc.search_page(6, "needle", false, 10).expect("search");
        assert_eq!(found.hits.len(), 1);
        assert_eq!(doc.text_cache_len(), 1);

        // Second search on page 6 hits cache and returns identical results
        let cached_found = doc
            .search_page(6, "needle", false, 10)
            .expect("cached search");
        assert_eq!(cached_found.hits, found.hits);
        assert_eq!(doc.text_cache_len(), 1);

        // Edit: delete page 0
        doc.delete_pages(&[0]).expect("delete page 0");
        assert_eq!(doc.text_cache_len(), 0); // cache cleared

        // Now page 5 has the keyword
        let new_found = doc
            .search_page(5, "needle", false, 10)
            .expect("search after delete");
        assert_eq!(new_found.hits.len(), 1);
        assert_eq!(doc.text_cache_len(), 1);

        // Former page 6 is now page 5, new page 6 does not have "needle"
        let page6_found = doc
            .search_page(6, "needle", false, 10)
            .expect("search page 6");
        assert!(page6_found.hits.is_empty());
    }

    #[test]
    fn text_cache_invalidates_on_redaction() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        // Page 0 has "Hello MuPDF"
        let found = doc.search_page(0, "mupdf", false, 10).unwrap();
        assert_eq!(found.hits.len(), 1);
        assert_eq!(doc.text_cache_len(), 1);

        // Add redaction over the hit area and apply it
        let hit_quad = found.hits[0].quads[0];
        let rect = Rect {
            x0: hit_quad.ul.x - 5.0,
            y0: hit_quad.ul.y - 5.0,
            x1: hit_quad.lr.x + 5.0,
            y1: hit_quad.lr.y + 5.0,
        };
        doc.add_redaction(0, rect).unwrap();
        doc.apply_redactions().unwrap();
        assert_eq!(doc.text_cache_len(), 0);

        // Redacted word cannot be found
        let found_after = doc.search_page(0, "mupdf", false, 10).unwrap();
        assert!(found_after.hits.is_empty());
    }

    /// Helvetica draws "AB", but the ToUnicode map says the text is 隱私 (U+96B1 U+79C1).
    fn to_unicode_pdf() -> Vec<u8> {
        let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap
                    /CMapName /Test-UCS def /CMapType 2 def
                    1 begincodespacerange <00> <FF> endcodespacerange
                    2 beginbfchar <41> <96B1> <42> <79C1> endbfchar
                    endcmap CMapName currentdict /CMap defineresource pop end end";
        let content = "BT /F1 24 Tf 72 700 Td (AB) Tj ET";
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
            &stream(content),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R >>",
            &stream(cmap),
        ])
    }

    #[test]
    fn searches_chinese_text_from_the_to_unicode_map() {
        // Search reads the text layer, not the glyphs, and needs no CJK font.
        let doc = PdfDocument::from_bytes(&to_unicode_pdf()).unwrap();
        assert_eq!(doc.search_page(0, "隱私", false, 10).unwrap().hits.len(), 1);
        assert_eq!(doc.search_page(0, "私", false, 10).unwrap().hits.len(), 1);
        assert!(doc.search_page(0, "AB", false, 10).unwrap().hits.is_empty());
    }

    #[test]
    fn gives_the_text_of_a_page_line_by_line() {
        use ipc_contract::validate::Validate;

        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let text = doc.page_text(0, 1000).unwrap();
        text.validate().unwrap();
        assert!(!text.truncated);
        let [line] = &text.lines[..] else {
            panic!("one line: {text:?}")
        };
        assert_eq!(line.text, "Hello MuPDF");
        // The line and its characters are where search finds the same text.
        let hit = doc.search_page(0, "mupdf", false, 1).unwrap().hits[0].quads[0];
        let m = line.text.chars().position(|c| c == 'M').unwrap();
        assert!(
            (line.quad.ul.x + line.edges[m] - hit.ul.x).abs() < 0.5,
            "{line:?} {hit:?}"
        );
        assert!((line.quad.ur.x - hit.ur.x).abs() < 0.5, "{line:?} {hit:?}");
        assert!((line.quad.ul.y - hit.ul.y).abs() < 0.5 && (line.quad.ll.y - hit.ll.y).abs() < 0.5);

        assert!(doc.page_text(1, 1000).unwrap().lines.is_empty());
        assert!(matches!(
            doc.page_text(2, 1000),
            Err(EngineError::PageOutOfRange(2))
        ));
    }

    #[test]
    fn page_text_stops_at_the_character_limit() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let text = doc.page_text(0, 5).unwrap();
        assert!(text.truncated);
        assert_eq!(text.lines[0].text, "Hello");
    }

    #[test]
    fn page_text_comes_from_the_to_unicode_map() {
        let doc = PdfDocument::from_bytes(&to_unicode_pdf()).unwrap();
        let text = doc.page_text(0, 1000).unwrap();
        assert_eq!(text.lines[0].text, "隱私");
        assert_eq!(text.lines[0].edges.len(), 3);
    }

    /// The two-page test PDF with an Encrypt dictionary for `filter` (nothing is encrypted, but
    /// MuPDF looks at the security handler before anything else).
    fn encrypted_with(filter: &str) -> Vec<u8> {
        let mut pdf = two_page_pdf();
        let trailer = b"trailer\n<< /Size 8 /Root 1 0 R";
        let at = pdf
            .windows(trailer.len())
            .position(|window| window == trailer)
            .expect("trailer");
        let encrypt = format!(" /Encrypt << /Filter /{filter} /V 4 /R 4 /Length 128 >>");
        let end = at + trailer.len();
        pdf.splice(end..end, encrypt.into_bytes());
        pdf
    }

    #[test]
    fn certificate_encryption_is_reported_as_unsupported() {
        assert!(matches!(
            PdfDocument::open(&encrypted_with("Adobe.PubSec"), Some("password")),
            Err(EngineError::UnsupportedEncryption)
        ));
    }

    #[test]
    fn reads_the_permission_bits() {
        const PRINT: i32 = 1 << 2;
        const COPY: i32 = 1 << 4;
        const PRINT_HQ: i32 = 1 << 11;
        let all = -4;
        assert_eq!(permissions_from(all, Some(6)), DocumentPermissions::ALL);
        assert_eq!(
            permissions_from(all & !COPY, Some(4)),
            DocumentPermissions {
                copy: false,
                ..DocumentPermissions::ALL
            }
        );
        // Without the high-quality bit, printing is low resolution from revision 3 on.
        let low_res = DocumentPermissions {
            print_high_quality: false,
            ..DocumentPermissions::ALL
        };
        assert_eq!(permissions_from(all & !PRINT_HQ, Some(3)), low_res);
        assert_eq!(permissions_from(all & !PRINT_HQ, None), low_res);
        assert_eq!(
            permissions_from(all & !PRINT_HQ, Some(2)),
            DocumentPermissions::ALL
        );
        // The high-quality bit alone does not allow printing.
        for revision in [Some(2), Some(6)] {
            assert_eq!(
                permissions_from(all & !PRINT & !COPY, revision),
                DocumentPermissions {
                    copy: false,
                    print: false,
                    print_high_quality: false,
                    ..DocumentPermissions::ALL
                }
            );
        }
        // Changing pages needs the assembly bit from revision 3 on, the modify bit before.
        const MODIFY: i32 = 1 << 3;
        const ASSEMBLE: i32 = 1 << 10;
        let pages_only = permissions_from(all & !MODIFY, Some(4));
        assert!(!pages_only.modify && pages_only.assemble);
        assert!(!permissions_from(all & !ASSEMBLE, Some(4)).assemble);
        assert!(permissions_from(all & !ASSEMBLE, Some(2)).assemble);
        assert!(!permissions_from(all & !MODIFY & !ASSEMBLE, Some(2)).assemble);
        // Filling in forms: bit 9 from revision 3 on, or bit 6, which covers it; before revision 3
        // bit 9 is reserved (and set), so only bit 6 counts (B2-09).
        const FILL_FORMS: i32 = 1 << 8;
        const ANNOTATE_BIT: i32 = 1 << 5;
        assert!(permissions_from(all & !ANNOTATE_BIT, Some(4)).fill_forms);
        assert!(permissions_from(all & !FILL_FORMS, Some(4)).fill_forms);
        assert!(!permissions_from(all & !FILL_FORMS & !ANNOTATE_BIT, Some(4)).fill_forms);
        assert!(!permissions_from(all & !ANNOTATE_BIT, Some(2)).fill_forms);
        assert!(permissions_from(all & !FILL_FORMS, Some(2)).fill_forms);
        // Annotating has a bit of its own (6), in every revision (B2-07).
        const ANNOTATE: i32 = 1 << 5;
        for revision in [Some(2), Some(4)] {
            let no_annotations = permissions_from(all & !ANNOTATE, revision);
            assert!(!no_annotations.annotate && no_annotations.modify && no_annotations.assemble);
        }
    }

    #[test]
    fn an_unencrypted_document_allows_everything() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        assert_eq!(doc.permissions(), DocumentPermissions::ALL);
    }

    #[test]
    fn knows_whether_there_is_an_outline() {
        assert!(
            !PdfDocument::from_bytes(&two_page_pdf())
                .unwrap()
                .has_outline()
        );
        let pdf = outline_pdf(1, &[("(Only)", 0, Some(0))]);
        assert!(PdfDocument::from_bytes(&pdf).unwrap().has_outline());
    }

    #[test]
    fn a_document_without_outline_has_no_entries() {
        let outline = PdfDocument::from_bytes(&two_page_pdf())
            .unwrap()
            .outline(100, 64)
            .unwrap();
        assert_eq!(outline, DocumentOutline::default());
    }

    #[test]
    fn stops_at_the_item_and_depth_limits() {
        let items: Vec<(String, u16, Option<usize>)> = (0..50)
            .map(|index| (format!("(Item {index})"), 0, Some(0)))
            .collect();
        let refs: Vec<(&str, u16, Option<usize>)> = items
            .iter()
            .map(|(title, depth, page)| (title.as_str(), *depth, *page))
            .collect();
        let outline = PdfDocument::from_bytes(&outline_pdf(1, &refs))
            .unwrap()
            .outline(10, 64)
            .unwrap();
        assert_eq!(outline.entries.len(), 10);
        assert!(outline.truncated);

        let nested = outline_pdf(
            1,
            &[
                ("(A)", 0, None),
                ("(B)", 1, None),
                ("(C)", 2, None),
                ("(D)", 0, None),
            ],
        );
        let outline = PdfDocument::from_bytes(&nested)
            .unwrap()
            .outline(100, 1)
            .unwrap();
        let titles: Vec<&str> = outline
            .entries
            .iter()
            .map(|entry| entry.title.as_str())
            .collect();
        assert_eq!(titles, ["A", "B", "D"]);
        assert!(outline.truncated);
    }

    #[test]
    fn a_cycle_in_the_outline_is_cut() {
        // B's /Next points back at A (A -> B -> A -> ...), and A.1's /First at its own parent.
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Outlines /First 5 0 R /Last 6 0 R /Count 2 >>",
            "<< /Title (A) /Parent 4 0 R /Next 6 0 R /First 7 0 R /Dest [3 0 R /XYZ 0 792 0] >>",
            "<< /Title (B) /Parent 4 0 R /Prev 5 0 R /Next 5 0 R /Dest [3 0 R /XYZ 0 792 0] >>",
            "<< /Title (A.1) /Parent 5 0 R /First 5 0 R /Dest [3 0 R /XYZ 0 792 0] >>",
        ]);
        let outline = PdfDocument::from_bytes(&pdf)
            .unwrap()
            .outline(10_000, 64)
            .unwrap();
        let titles: Vec<&str> = outline
            .entries
            .iter()
            .map(|entry| entry.title.as_str())
            .collect();
        assert_eq!(titles, ["A", "A.1", "B"]);
        assert!(outline.truncated);
    }

    #[test]
    fn actions_are_recognised_and_never_resolved_to_pages() {
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /Outlines 4 0 R /Names << /Dests 12 0 R >> >>",
            "<< /Type /Pages /Kids [3 0 R 13 0 R] /Count 2 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Outlines /First 5 0 R /Last 11 0 R /Count 7 >>",
            "<< /Title (Web) /Parent 4 0 R /Next 6 0 R /A << /S /URI /URI (https://example.invalid/) >> >>",
            "<< /Title (Run) /Parent 4 0 R /Prev 5 0 R /Next 7 0 R /A << /S /Launch /F (calc.exe) >> >>",
            "<< /Title (Other) /Parent 4 0 R /Prev 6 0 R /Next 8 0 R /A << /S /GoToR /F << /Type /Filespec /UF (other.pdf) >> /D [0 /Fit] >> >>",
            "<< /Title (Script) /Parent 4 0 R /Prev 7 0 R /Next 9 0 R /A << /S /JavaScript /JS (app.alert\\(1\\)) >> >>",
            "<< /Title (Bad page) /Parent 4 0 R /Prev 8 0 R /Next 10 0 R /Dest [99 /Fit] >>",
            "<< /Title (Named) /Parent 4 0 R /Prev 9 0 R /Next 11 0 R /Dest (second) >>",
            "<< /Title (GoTo) /Parent 4 0 R /Prev 10 0 R /A << /S /GoTo /D [13 0 R /Fit] >> >>",
            "<< /Names [(second) [13 0 R /XYZ 0 792 0]] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ]);
        let outline = PdfDocument::from_bytes(&pdf)
            .unwrap()
            .outline(10, 64)
            .unwrap();
        let targets: Vec<OutlineTarget> = outline
            .entries
            .iter()
            .map(|entry| entry.target.clone())
            .collect();
        assert_eq!(
            targets,
            [
                OutlineTarget::Uri("https://example.invalid/".to_owned()),
                OutlineTarget::Blocked {
                    action: BlockedAction::Launch,
                    target: Some("calc.exe".to_owned())
                },
                OutlineTarget::Blocked {
                    action: BlockedAction::RemoteGoTo,
                    target: Some("other.pdf".to_owned())
                },
                OutlineTarget::Blocked {
                    action: BlockedAction::JavaScript,
                    target: None
                },
                // Page 100 of 2: the caller drops it against the page count.
                OutlineTarget::Page(99),
                OutlineTarget::Page(1),
                OutlineTarget::Page(1),
            ]
        );
    }

    fn pixel(page: &RenderedPage, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * page.width + x) * 4) as usize;
        page.rgba[at..at + 4].try_into().unwrap()
    }

    fn dark_pixels(page: &RenderedPage, x0: u32, y0: u32, x1: u32, y1: u32) -> usize {
        (y0..y1)
            .flat_map(|y| (x0..x1).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(page, x, y)[0] < 128)
            .count()
    }

    #[test]
    fn exports_a_page_as_a_png_file() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let (width_pt, height_pt) = doc.page_size(0).unwrap();
        let png = doc.render_png(0, 150.0 / 72.0).unwrap();
        assert!(png.starts_with(&ipc_contract::validate::PNG_SIGNATURE));
        // IHDR: width and height, big-endian, right after the signature and chunk header.
        let size = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert_eq!(size(16), (width_pt * 150.0 / 72.0).ceil() as u32);
        assert_eq!(size(20), (height_pt * 150.0 / 72.0).ceil() as u32);
        assert!(matches!(
            doc.render_png(0, 1000.0),
            Err(EngineError::InvalidScale)
        ));
    }

    /// Every dictionary of `doc`: each object's, and those written directly inside it.
    fn every_dictionary(doc: &MuPdfDocument) -> Vec<PdfObject> {
        let mut found = Vec::new();
        for number in 1..doc.xref_len().unwrap() {
            let Some(object) = doc.xref_object(number as i32).unwrap() else {
                continue;
            };
            let mut pending = vec![object];
            while let Some(node) = pending.pop() {
                let children: Vec<PdfObject> = if node.is_dict().unwrap() {
                    (0..node.dict_len().unwrap())
                        .filter_map(|index| node.get_dict_val(index as i32).unwrap())
                        .collect()
                } else if node.is_array().unwrap() {
                    (0..node.len().unwrap())
                        .filter_map(|index| node.get_array(index as i32).unwrap())
                        .collect()
                } else {
                    Vec::new()
                };
                pending.extend(
                    children
                        .into_iter()
                        .filter(|child| !child.is_indirect().unwrap()),
                );
                if node.is_dict().unwrap() {
                    found.push(node);
                }
            }
        }
        found
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    #[test]
    fn the_privacy_export_leaves_no_metadata() {
        const AUTHOR: &[u8] = b"Jane Q. Private-Author";
        let original = corpus("benign/metadata-full.pdf");
        assert!(contains(&original, AUTHOR), "the sample names its author");
        let doc = PdfDocument::from_bytes(&original).unwrap();
        let id = [0xA5; 16];
        let mut copy = Vec::new();
        let written = doc.privacy_copy(&id, &mut copy).unwrap();
        assert_eq!(written, copy.len() as u64);

        // Not in the file, and not in any of its streams once decoded.
        assert!(!contains(&copy, AUTHOR));
        let exported = PdfDocument::from_bytes(&copy).unwrap();
        let trailer = exported.doc.trailer().unwrap();
        assert!(trailer.get_dict("Info").unwrap().is_none());
        let first_id = trailer
            .get_dict("ID")
            .unwrap()
            .and_then(|id| id.get_array(0).unwrap())
            .and_then(|first| first.as_bytes().ok());
        assert_eq!(first_id, Some("a5".repeat(16).into_bytes()));
        let dictionaries = every_dictionary(&exported.doc);
        assert!(dictionaries.len() > 5, "{}", dictionaries.len());
        for dict in &dictionaries {
            for key in ["Metadata", "PieceInfo", "LastModified", "Thumb"] {
                assert!(dict.get_dict(key).unwrap().is_none(), "/{key} is left");
            }
            if dict.is_stream().unwrap() {
                assert!(!contains(&dict.read_stream().unwrap(), AUTHOR));
            }
        }
        // The sticky note is still there, without its author and dates.
        let note = dictionaries
            .iter()
            .find(|dict| {
                dict.get_dict("Subtype")
                    .unwrap()
                    .is_some_and(|subtype| subtype.as_name().unwrap() == b"Text")
            })
            .expect("the note");
        for key in ["T", "M", "CreationDate"] {
            assert!(note.get_dict(key).unwrap().is_none(), "/{key} of the note");
        }
        assert!(note.get_dict("Contents").unwrap().is_some());

        // The same page.
        assert_eq!(
            exported.render(0, 1.0, 0).unwrap(),
            doc.render(0, 1.0, 0).unwrap()
        );
        // The open document is not changed.
        assert!(
            doc.doc
                .trailer()
                .unwrap()
                .get_dict("Info")
                .unwrap()
                .is_some()
        );
        let mut again = Vec::new();
        doc.privacy_copy(&[0x5A; 16], &mut again).unwrap();
        assert!(!contains(&again, AUTHOR));
    }

    #[test]
    fn the_privacy_export_keeps_form_field_names_and_refuses_encrypted_documents() {
        let form = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R << /Subtype /Square /Rect [10 10 50 50] /T (Direct Author) /M (D:20260102) >>] >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (customer_name) /Rect [72 700 272 720] /V (x) >>",
        ]);
        let doc = PdfDocument::from_bytes(&form).unwrap();
        let mut copy = Vec::new();
        doc.privacy_copy(&[1; 16], &mut copy).unwrap();
        // The field keeps its name; the annotation written directly in /Annots loses its author.
        assert!(contains(&copy, b"customer_name"));
        assert!(!contains(&copy, b"Direct Author"));

        let encrypted = corpus("benign/encrypted-aes256.pdf");
        let doc = PdfDocument::open(&encrypted, Some("user")).unwrap();
        assert!(doc.is_encrypted());
        assert!(matches!(
            doc.privacy_copy(&[1; 16], &mut Vec::new()),
            Err(EngineError::EncryptedCopy)
        ));
    }

    #[test]
    fn a_copy_without_the_pictures_metadata_leaves_the_document_as_it_was() {
        let sample = corpus("benign/photo-exif.pdf");
        let doc = PdfDocument::from_bytes(&sample).unwrap();
        let before = doc.render(0, 1.0, 0).unwrap();
        let mut copy = Vec::new();
        let made = doc.exif_clean_copy(&mut copy).unwrap();
        assert_eq!(
            (made.bytes, made.pictures, made.cleaned),
            (copy.len() as u64, 1, 1)
        );
        assert!(!contains(&copy, b"Canon"));
        // The open document still has its picture as it was, and saves it as it was.
        assert_eq!(doc.render(0, 1.0, 0).unwrap(), before);
        let mut saved = Vec::new();
        doc.save(&mut saved).unwrap();
        assert!(contains(&saved, b"Canon"));
        // The copy draws the same page.
        assert_eq!(
            PdfDocument::from_bytes(&copy)
                .unwrap()
                .render(0, 1.0, 0)
                .unwrap(),
            before
        );

        // Encrypted: the worker keeps no password to encrypt the copy again. Signed: the
        // signatures would not hold.
        let encrypted =
            PdfDocument::open(&corpus("benign/encrypted-aes256.pdf"), Some("user")).unwrap();
        assert!(matches!(
            encrypted.exif_clean_copy(&mut Vec::new()),
            Err(EngineError::EncryptedCopy)
        ));
        let signed = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).unwrap();
        let mut out = Vec::new();
        assert!(matches!(
            signed.exif_clean_copy(&mut out),
            Err(EngineError::Signed)
        ));
        assert!(out.is_empty(), "nothing was written");
    }

    #[test]
    fn exports_a_page_as_a_jpeg_file() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let scale = 150.0 / 72.0;
        let jpeg = doc.render_jpeg(0, scale).unwrap();
        assert!(jpeg.starts_with(&ipc_contract::validate::JPEG_SIGNATURE));

        // MuPDF opens it: a Letter page at 150 dpi is 1275 x 1650 pixels.
        let decoded = mupdf::Image::from_bytes(&jpeg)
            .and_then(|image| image.to_pixmap())
            .expect("a JPEG file MuPDF can open");
        assert_eq!((decoded.width(), decoded.height()), (1275, 1650));
        // The same picture as the page rendered for the screen, up to JPEG's small losses: rows,
        // their order and the colour channels are where they belong.
        let page = doc.render(0, scale, 0).unwrap();
        assert_eq!((page.width, page.height), (1275, 1650));
        let channels = usize::from(decoded.n());
        assert_eq!(channels, 3, "RGB");
        let stride = usize::try_from(decoded.stride()).unwrap();
        let mut difference = 0u64;
        for (y, row) in decoded.samples().chunks_exact(stride).enumerate() {
            for x in 0..page.width as usize {
                let jpeg = &row[x * 3..x * 3 + 3];
                let screen = &page.rgba[(y * page.width as usize + x) * 4..][..3];
                for (a, b) in jpeg.iter().zip(screen) {
                    difference += u64::from(a.abs_diff(*b));
                }
            }
        }
        let mean = difference as f64 / (1275.0 * 1650.0 * 3.0);
        assert!(mean < 2.0, "mean difference {mean}");
        assert!(
            page.rgba.iter().any(|&value| value < 128),
            "the page has dark marks"
        );

        assert!(matches!(
            doc.render_jpeg(0, 1000.0),
            Err(EngineError::InvalidScale)
        ));
    }

    #[test]
    fn exports_a_page_as_a_tiff_file_with_the_pixels_of_the_png() {
        use crate::tiff::tests::{decode, mupdf_rgb};

        // Text and vector graphics, a photograph, a scan.
        for (name, scale, dpi) in [
            ("benign/mixed-text-zh-en.pdf", 1.0, [72, 1]),
            ("benign/photo-exif.pdf", 150.0 / 72.0, [150, 1]),
            ("benign/scanned-text.pdf", 300.0 / 72.0, [300, 1]),
            // A page with /Rotate, and one that is all colour.
            ("benign/rotated-page.pdf", 150.0 / 72.0, [150, 1]),
            ("benign/image-only.pdf", 150.0 / 72.0, [150, 1]),
            // A resolution a page too large for the limits may come down to, and an odd width.
            ("benign/mixed-text-zh-en.pdf", 0.7513, [54_094, 1000]),
        ] {
            let doc = PdfDocument::from_bytes(&corpus(name)).unwrap();
            let tiff = doc.render_tiff(0, scale).unwrap();
            assert!(tiff.starts_with(&ipc_contract::validate::TIFF_SIGNATURE));
            let decoded = decode(&tiff);
            let (width, height, png) = mupdf_rgb(&doc.render_png(0, scale).unwrap());
            assert_eq!((decoded.width, decoded.height), (width, height), "{name}");
            assert!(decoded.rgb == png, "{name}: the pixels of the PNG");
            assert!(mupdf_rgb(&tiff) == (width, height, png), "{name}: MuPDF");
            assert!(decoded.rgb.iter().any(|&value| value < 128), "{name}");
            // The resolution is the one drawn at, and gives the page its size back.
            for tag in [282, 283] {
                let [over, under] = decoded.tag(tag)[..] else {
                    panic!("a fraction")
                };
                assert_eq!(over * dpi[1], dpi[0] * under, "{name}");
            }
        }

        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        assert!(matches!(
            doc.render_tiff(0, 1000.0),
            Err(EngineError::InvalidScale)
        ));
        // Past the raster limits: refused before anything is drawn.
        assert!(matches!(
            doc.render_tiff(0, 60.0),
            Err(EngineError::TooLarge { .. })
        ));
    }

    #[test]
    fn reports_pages_and_sizes() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        assert_eq!(doc.page_count().unwrap(), 2);
        assert_eq!(doc.page_size(0).unwrap(), (612.0, 792.0));
    }

    #[test]
    fn renders_opaque_rgba_with_graphics_and_text() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let page = doc.render(0, 1.0, 0).unwrap();

        assert_eq!((page.width, page.height), (612, 792));
        assert_eq!(page.rgba.len(), 612 * 792 * 4);
        let (pixels, rest) = page.rgba.as_chunks::<4>();
        assert!(rest.is_empty());
        assert!(pixels.iter().all(|px| px[3] == 255), "must be opaque");
        // Square: PDF y=200 is 792-200=592 from the top.
        assert_eq!(pixel(&page, 200, 592), [0, 0, 0, 255]);
        assert_eq!(pixel(&page, 10, 10), [255, 255, 255, 255]);
        // Text drawn with the bundled base-14 Helvetica (baseline at y=700 -> 92 from top).
        assert!(
            dark_pixels(&page, 72, 60, 320, 95) > 200,
            "Helvetica text must render"
        );
        // The blank page is entirely white.
        let blank = doc.render(1, 0.5, 0).unwrap();
        assert!(
            blank
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| *px == [255; 4])
        );
    }

    #[test]
    fn scales_and_rotates() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let scaled = doc.render(0, 2.0, 0).unwrap();
        assert_eq!((scaled.width, scaled.height), (1224, 1584));

        let rotated = doc.render(0, 1.0, 90).unwrap();
        assert_eq!((rotated.width, rotated.height), (792, 612));
        // Clockwise quarter turn of a W x H image maps (x, y) to (H - y, x): the square's centre
        // (200, 592) lands on (200, 200); a counter-clockwise turn would put it at (592, 412).
        assert_eq!(pixel(&rotated, 200, 200), [0, 0, 0, 255]);
        assert_eq!(pixel(&rotated, 592, 412), [255, 255, 255, 255]);
    }

    #[test]
    fn rejects_bad_render_requests_before_rendering() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        assert!(matches!(
            doc.render(2, 1.0, 0),
            Err(EngineError::PageOutOfRange(2))
        ));
        assert!(matches!(
            doc.render(0, 0.0, 0),
            Err(EngineError::InvalidScale)
        ));
        assert!(matches!(
            doc.render(0, f32::NAN, 0),
            Err(EngineError::InvalidScale)
        ));
        assert!(matches!(
            doc.render(0, 1.0, 45),
            Err(EngineError::InvalidRotation)
        ));
        assert!(matches!(
            doc.render(0, 64.0, 0),
            Err(EngineError::TooLarge { .. })
        ));
    }

    /// A region of a page (B3-09) has the pixels the whole page has there, upright or turned:
    /// text and graphics exactly; a picture within a few levels, as MuPDF resamples only the
    /// part of it that is drawn.
    #[test]
    fn a_region_is_that_part_of_the_whole_page() {
        let region = |x, y, width, height| RasterRegion {
            x,
            y,
            width,
            height,
        };
        for (bytes, tolerance) in [(two_page_pdf(), 0), (corpus("benign/image-only.pdf"), 8)] {
            let doc = PdfDocument::from_bytes(&bytes).unwrap();
            for rotation in [
                Rotation::None,
                Rotation::Cw90,
                Rotation::Cw180,
                Rotation::Cw270,
            ] {
                let whole = doc.render(0, 1.5, rotation.degrees()).unwrap();
                for (x, y) in [(0, 0), (37, 81), (whole.width - 300, whole.height - 211)] {
                    let part = doc
                        .render_region(0, 1.5, rotation, region(x, y, 300, 211), false)
                        .unwrap();
                    assert_eq!((part.width, part.height), (300, 211));
                    for row in 0..211 {
                        let at = |page: &RenderedPage, x: u32, y: u32| {
                            ((y * page.width + x) * 4) as usize
                        };
                        let from = at(&whole, x, y + row);
                        let expected = &whole.rgba[from..from + 300 * 4];
                        let actual = &part.rgba[at(&part, 0, row)..at(&part, 0, row + 1)];
                        let off = expected
                            .iter()
                            .zip(actual)
                            .map(|(a, b)| a.abs_diff(*b))
                            .max();
                        assert!(
                            off <= Some(tolerance),
                            "{rotation:?} at ({x}, {y}), row {row}: {off:?} levels off"
                        );
                    }
                }
            }
        }
    }

    /// Far in, only a region can be drawn: the whole page would exceed the raster limits.
    #[test]
    fn a_region_of_a_page_too_large_to_render_whole() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        assert!(matches!(
            doc.render(0, 20.0, 0),
            Err(EngineError::TooLarge { .. })
        ));
        // The square's middle, (200, 592) at 1:1.
        let square = RasterRegion {
            x: 3900,
            y: 11740,
            width: 200,
            height: 200,
        };
        let part = doc
            .render_region(0, 20.0, Rotation::None, square, false)
            .unwrap();
        assert_eq!(pixel(&part, 100, 100), [0, 0, 0, 255]);

        let refused =
            |page, scale, region| doc.render_region(page, scale, Rotation::None, region, false);
        let past_the_edge = RasterRegion {
            x: 612 * 20 - 199,
            ..square
        };
        assert!(matches!(
            refused(0, 20.0, past_the_edge),
            Err(EngineError::InvalidRegion)
        ));
        let too_large = RasterRegion {
            x: 0,
            y: 0,
            width: 4097,
            height: 4096,
        };
        assert!(matches!(
            refused(0, 20.0, too_large),
            Err(EngineError::InvalidRegion)
        ));
        assert!(matches!(
            refused(0, f32::NAN, square),
            Err(EngineError::InvalidScale)
        ));
        assert!(matches!(
            refused(2, 20.0, square),
            Err(EngineError::PageOutOfRange(2))
        ));
    }

    #[test]
    fn huge_media_box_is_rejected_instead_of_allocated() {
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1000000000 1000000000] >>",
        ]);
        let doc = PdfDocument::from_bytes(&pdf).unwrap();
        assert!(matches!(
            doc.render(0, 1.0, 0),
            Err(EngineError::TooLarge { .. })
        ));
    }

    #[test]
    fn non_pdf_input_is_rejected() {
        assert!(matches!(
            PdfDocument::from_bytes(b""),
            Err(EngineError::NotPdf)
        ));
        assert!(matches!(
            PdfDocument::from_bytes(b"This is a plain text file with a .pdf extension.\n"),
            Err(EngineError::NotPdf)
        ));
    }

    #[test]
    fn garbage_after_the_header_does_not_panic() {
        let result = PdfDocument::from_bytes(b"%PDF-1.7\n\x00\xff garbage without objects");
        if let Ok(doc) = result {
            assert!(doc.page_count().is_ok());
        }
    }

    /// The JavaScript engine is compiled out: even an explicit request cannot enable it.
    /// (Test-only call; production code must never call `enable_js`.)
    #[test]
    fn javascript_is_compiled_out() {
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /JavaScript /JS (app.alert\\(1\\)) >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ]);
        let mut doc = mupdf::pdf::PdfDocument::from_bytes(&pdf).unwrap();
        doc.enable_js().unwrap();
        assert!(!doc.is_js_supported().unwrap());
    }

    /// MuPDF 1.28 adds a Markdown reader that also guesses Markdown from a file's contents.
    /// The fork's build.rs compiles it out (`FZ_ENABLE_MD=0`), so the worker keeps the
    /// readers it had with MuPDF 1.27.2.
    #[test]
    fn markdown_reader_is_compiled_out() {
        assert!(mupdf::Document::recognize("application/pdf").unwrap());
        assert!(!mupdf::Document::recognize("text/markdown").unwrap());
        assert!(!mupdf::Document::recognize("notes.md").unwrap());
    }

    fn corpus(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/corpus")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    fn saved(doc: &PdfDocument) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        let (bytes, incremental) = doc.save(&mut out).expect("save");
        assert_eq!(bytes, out.len() as u64);
        (out, incremental)
    }

    /// One page with a highlighter mark (4), a note (5) with its pop-up (6) and a reply (10), a
    /// square (7), a link (8) and a form field (9) (B2-07).
    fn annotated_pdf() -> Vec<u8> {
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [9 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R] >>",
            "<< /Type /Annot /Subtype /Highlight /Rect [72 700 200 720] /QuadPoints [72 720 200 720 72 700 200 700] /C [1 0.92 0] /P 3 0 R >>",
            "<< /Type /Annot /Subtype /Text /Rect [300 700 320 720] /Contents (Existing  note\ttext) /Popup 6 0 R /P 3 0 R >>",
            "<< /Type /Annot /Subtype /Popup /Rect [320 600 520 700] /Parent 5 0 R >>",
            "<< /Type /Annot /Subtype /Square /Rect [100 100 200 200] /C [1 0 0] >>",
            "<< /Type /Annot /Subtype /Link /Rect [72 50 200 70] /A << /S /URI /URI (https://example.com) >> >>",
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /Rect [72 400 200 420] /P 3 0 R >>",
            "<< /Type /Annot /Subtype /Text /Rect [330 700 350 720] /Contents (A reply) /IRT 5 0 R >>",
        ])
    }

    /// Whether `rect` covers `area` (x0, y0, x1, y1) and not much more: a highlighter mark shows
    /// a little beyond the text it marks.
    fn covers(rect: Rect, [x0, y0, x1, y1]: [f32; 4]) -> bool {
        let margin = |outer: f32, inner: f32| (0.0..15.0).contains(&(outer - inner));
        margin(x0, rect.x0) && margin(y0, rect.y0) && margin(rect.x1, x1) && margin(rect.y1, y1)
    }

    fn annotation(doc: &PdfDocument, page: u32, id: u32) -> Option<PageAnnotation> {
        doc.page_annotations(page)
            .expect("annotations")
            .into_iter()
            .find(|annotation| annotation.id == AnnotationId(id))
    }

    #[test]
    fn lists_a_pages_annotations_but_not_its_links_fields_or_pop_ups() {
        let doc = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        let listed = doc.page_annotations(0).expect("annotations");
        let kinds: Vec<(u32, AnnotationKind)> = listed
            .iter()
            .map(|annotation| (annotation.id.0, annotation.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (4, AnnotationKind::Highlight),
                (5, AnnotationKind::Note),
                (7, AnnotationKind::Rectangle),
            ]
        );
        let highlight = &listed[0];
        assert_eq!(highlight.color, Some(HighlightColor::Yellow));
        // Page space, origin at the top left: where it shows, the marked area and a little more.
        assert!(covers(highlight.rect, [72.0, 72.0, 200.0, 92.0]));
        // A note's text is cleaned like any text from a PDF, and same-page replies attach to it
        // rather than appearing as standalone notes (ADR 0035).
        assert_eq!(listed[1].text.as_deref(), Some("Existing note text"));
        assert_eq!(listed[1].replies.len(), 1);
        assert_eq!(listed[1].replies[0].id, AnnotationId(10));
        assert_eq!(listed[1].replies[0].text, "A reply");
        assert_eq!(listed[2].color, None);
        assert!(matches!(
            doc.page_annotations(1),
            Err(EngineError::PageOutOfRange(1))
        ));
    }

    #[test]
    fn highlights_and_notes_are_standard_annotations_that_say_nothing_of_who_made_them() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let quad = Quad {
            ul: Point { x: 72.0, y: 56.0 },
            ur: Point { x: 300.0, y: 56.0 },
            ll: Point { x: 72.0, y: 100.0 },
            lr: Point { x: 300.0, y: 100.0 },
        };
        let mark = |page: u32, quads: Vec<Quad>| HighlightMark { page, quads };
        doc.add_highlights(&[mark(0, vec![quad])], HighlightColor::Green)
            .expect("highlight");
        doc.add_note(1, Point { x: 100.0, y: 120.0 }, "第一行\nsecond line")
            .expect("note");
        // A mark that does not fit leaves the document as it was, its other pages too.
        for wrong in [
            vec![mark(1, vec![quad]), mark(0, vec![])],
            vec![mark(1, vec![quad]), mark(5, vec![quad])],
            vec![mark(1, vec![quad]), mark(1, vec![quad])],
        ] {
            assert!(doc.add_highlights(&wrong, HighlightColor::Green).is_err());
        }

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let [highlight] = &reopened.page_annotations(0).expect("annotations")[..] else {
            panic!("one highlight");
        };
        assert_eq!(highlight.kind, AnnotationKind::Highlight);
        assert_eq!(highlight.color, Some(HighlightColor::Green));
        assert!(covers(highlight.rect, [72.0, 56.0, 300.0, 100.0]));
        let [note] = &reopened.page_annotations(1).expect("annotations")[..] else {
            panic!("one note");
        };
        assert_eq!(note.kind, AnnotationKind::Note);
        assert_eq!(note.text.as_deref(), Some("第一行\nsecond line"));
        // Standard PDF: a highlight with QuadPoints and an appearance; nothing about who made
        // them or when.
        let annotations: Vec<PdfObject> = every_dictionary(&reopened.doc)
            .into_iter()
            .filter(|dict| {
                dict.get_dict("Type")
                    .ok()
                    .flatten()
                    .and_then(|name| name.as_name().ok())
                    == Some(b"Annot".to_vec())
            })
            .collect();
        assert!(annotations.len() >= 2);
        for dict in &annotations {
            for key in ["T", "M", "CreationDate", "NM"] {
                assert!(dict.get_dict(key).unwrap().is_none(), "/{key} in {dict:?}");
            }
        }
        assert!(annotations.iter().any(|dict| {
            dict.get_dict("QuadPoints").unwrap().is_some() && dict.get_dict("AP").unwrap().is_some()
        }));
    }

    #[test]
    fn text_marks_underline_strikeout_squiggly_have_appearance_and_are_saved() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let quad1 = Quad {
            ul: Point { x: 72.0, y: 56.0 },
            ur: Point { x: 300.0, y: 56.0 },
            ll: Point { x: 72.0, y: 100.0 },
            lr: Point { x: 300.0, y: 100.0 },
        };
        let quad2 = Quad {
            ul: Point { x: 72.0, y: 120.0 },
            ur: Point { x: 300.0, y: 120.0 },
            ll: Point { x: 72.0, y: 140.0 },
            lr: Point { x: 300.0, y: 140.0 },
        };
        let quad3 = Quad {
            ul: Point { x: 72.0, y: 160.0 },
            ur: Point { x: 300.0, y: 160.0 },
            ll: Point { x: 72.0, y: 180.0 },
            lr: Point { x: 300.0, y: 180.0 },
        };
        let mark = |quads: Vec<Quad>| HighlightMark { page: 0, quads };

        doc.add_text_marks(
            TextMarkKind::Underline,
            &[mark(vec![quad1])],
            HighlightColor::Blue,
        )
        .expect("underline");
        doc.add_text_marks(
            TextMarkKind::StrikeOut,
            &[mark(vec![quad2])],
            HighlightColor::Pink,
        )
        .expect("strikeout");
        doc.add_text_marks(
            TextMarkKind::Squiggly,
            &[mark(vec![quad3])],
            HighlightColor::Yellow,
        )
        .expect("squiggly");

        let annots = doc.page_annotations(0).expect("annotations");
        assert_eq!(annots.len(), 3);
        assert_eq!(annots[0].kind, AnnotationKind::Underline);
        assert_eq!(annots[0].color, Some(HighlightColor::Blue));
        assert_eq!(annots[1].kind, AnnotationKind::StrikeOut);
        assert_eq!(annots[1].color, Some(HighlightColor::Pink));
        assert_eq!(annots[2].kind, AnnotationKind::Squiggly);
        assert_eq!(annots[2].color, Some(HighlightColor::Yellow));

        // Changing color works for all markup kinds
        doc.set_highlight_color(0, annots[0].id, HighlightColor::Green)
            .expect("color change");
        assert_eq!(
            doc.page_annotations(0).unwrap()[0].color,
            Some(HighlightColor::Green)
        );

        // Save and reopen
        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let reopened_annots = reopened.page_annotations(0).expect("annotations");
        assert_eq!(reopened_annots.len(), 3);
        assert_eq!(reopened_annots[0].kind, AnnotationKind::Underline);
        assert_eq!(reopened_annots[0].color, Some(HighlightColor::Green));
        assert_eq!(reopened_annots[1].kind, AnnotationKind::StrikeOut);
        assert_eq!(reopened_annots[1].color, Some(HighlightColor::Pink));
        assert_eq!(reopened_annots[2].kind, AnnotationKind::Squiggly);
        assert_eq!(reopened_annots[2].color, Some(HighlightColor::Yellow));

        // Appearance streams exist for all 3 annotations
        let dicts = every_dictionary(&reopened.doc);
        let markup_dicts: Vec<_> = dicts
            .into_iter()
            .filter(|dict| {
                dict.get_dict("Type")
                    .ok()
                    .flatten()
                    .and_then(|n| n.as_name().ok())
                    == Some(b"Annot".to_vec())
            })
            .collect();
        assert!(markup_dicts.len() >= 3);
        for dict in &markup_dicts {
            assert!(
                dict.get_dict("AP").unwrap().is_some(),
                "missing AP appearance"
            );
            assert!(
                dict.get_dict("QuadPoints").unwrap().is_some(),
                "missing QuadPoints"
            );
            for key in ["T", "M", "CreationDate", "NM"] {
                assert!(dict.get_dict(key).unwrap().is_none(), "/{key} in markup");
            }
        }

        // Deleting removes the annotation
        let mut doc = reopened;
        doc.delete_annotation(0, reopened_annots[1].id)
            .expect("delete");
        let remaining = doc.page_annotations(0).expect("annotations");
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].kind, AnnotationKind::Underline);
        assert_eq!(remaining[1].kind, AnnotationKind::Squiggly);
    }

    /// The line of `layer` that starts with `start`.
    fn line_starting<'a>(layer: &'a TextLayer, start: &str) -> &'a ipc_contract::types::TextLine {
        layer
            .lines
            .iter()
            .find(|line| line.text.starts_with(start))
            .unwrap_or_else(|| panic!("no line starting {start:?} in {:?}", layer.lines))
    }

    /// The quad of `part` of `line`, a line written across the page, as the text selection
    /// makes it.
    fn quad_of(line: &ipc_contract::types::TextLine, part: &str) -> Quad {
        let byte = line.text.find(part).expect("part of the line");
        let from = line.text[..byte].chars().count();
        let to = from + part.chars().count();
        let q = line.quad;
        assert!(
            (q.ul.y - q.ur.y).abs() < 0.01,
            "a line across the page: {q:?}"
        );
        let x = |at: usize| q.ul.x + line.edges[at];
        Quad {
            ul: Point {
                x: x(from),
                y: q.ul.y,
            },
            ur: Point {
                x: x(to),
                y: q.ur.y,
            },
            ll: Point {
                x: x(from),
                y: q.ll.y,
            },
            lr: Point {
                x: x(to),
                y: q.lr.y,
            },
        }
    }

    #[test]
    fn an_annotation_summary_lists_annotations_as_the_page_is_read_with_the_text_marks_cover() {
        let mut doc =
            PdfDocument::from_bytes(&corpus("benign/mixed-text-zh-en.pdf")).expect("open");
        let layer = doc.page_text(0, 10_000).expect("text");
        let english = line_starting(&layer, "Privacy-first").clone();
        let chinese = line_starting(&layer, "隱私").clone();
        let mark = |quads: Vec<Quad>| HighlightMark { page: 0, quads };
        // From the end of one line to the start of the next, added first.
        doc.add_highlights(
            &[mark(vec![
                quad_of(&english, "Reader"),
                quad_of(&chinese, "隱私優先"),
            ])],
            HighlightColor::Yellow,
        )
        .expect("across two lines");
        // Further left on the same line, added after.
        doc.add_highlights(
            &[mark(vec![quad_of(&english, "PDF")])],
            HighlightColor::Green,
        )
        .expect("on one line");
        doc.add_ink(
            0,
            &[vec![
                Point { x: 100.0, y: 600.0 },
                Point { x: 200.0, y: 650.0 },
            ]],
            InkColor::Black,
            InkWidth::Thin,
        )
        .expect("drawing");
        doc.add_stamp(
            0,
            Rect {
                x0: 300.0,
                y0: 400.0,
                x1: 400.0,
                y1: 450.0,
            },
            StampName::Draft,
        )
        .expect("stamp");
        doc.add_note(0, Point { x: 400.0, y: 10.0 }, "第一行\nsecond\tline")
            .expect("note");

        let summary = doc.annotation_summary().expect("summary");
        let listed: Vec<(u32, AnnotationSummaryKind, &str)> = summary
            .items
            .iter()
            .map(|item| (item.page_index, item.kind, item.text.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (0, AnnotationSummaryKind::Note, "第一行\nsecond line"),
                (0, AnnotationSummaryKind::Highlight, "PDF"),
                (0, AnnotationSummaryKind::Highlight, "Reader隱私優先"),
                (0, AnnotationSummaryKind::Stamp, ""),
                (0, AnnotationSummaryKind::Ink, ""),
            ]
        );
        assert!(!summary.truncated);
        // Each item has an id matching the page's annotation id.
        let page_annos = doc.page_annotations(0).expect("page annotations");
        for item in &summary.items {
            assert!(
                page_annos.iter().any(|pa| pa.id == item.id),
                "summary item id {:?} not found in page annotations",
                item.id
            );
        }
        // What the main process accepts.
        ipc_contract::validate::Validate::validate(&summary).expect("valid");

        // Links, fields, shapes and pop-ups are not listed; same-page replies attach to their parent.
        let others = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        let summary_others = others.annotation_summary().expect("summary");
        let kinds: Vec<AnnotationSummaryKind> =
            summary_others.items.iter().map(|item| item.kind).collect();
        assert_eq!(
            kinds,
            [
                AnnotationSummaryKind::Highlight,
                AnnotationSummaryKind::Note,
                AnnotationSummaryKind::Rectangle,
            ]
        );
        assert_eq!(summary_others.items[1].replies.len(), 1);
        assert_eq!(summary_others.items[1].replies[0].text, "A reply");
        let empty = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        assert_eq!(
            empty.annotation_summary().expect("summary").items,
            Vec::new()
        );
    }

    #[test]
    fn an_annotation_summary_lists_underline_strikeout_squiggly_with_covered_text() {
        let mut doc =
            PdfDocument::from_bytes(&corpus("benign/mixed-text-zh-en.pdf")).expect("open");
        let layer = doc.page_text(0, 10_000).expect("text");
        let english = line_starting(&layer, "Privacy-first").clone();
        let mark = |quads: Vec<Quad>| HighlightMark { page: 0, quads };

        doc.add_text_marks(
            TextMarkKind::Underline,
            &[mark(vec![quad_of(&english, "Privacy")])],
            HighlightColor::Blue,
        )
        .expect("underline");
        doc.add_text_marks(
            TextMarkKind::StrikeOut,
            &[mark(vec![quad_of(&english, "first")])],
            HighlightColor::Pink,
        )
        .expect("strikeout");
        doc.add_text_marks(
            TextMarkKind::Squiggly,
            &[mark(vec![quad_of(&english, "PDF")])],
            HighlightColor::Yellow,
        )
        .expect("squiggly");

        let summary = doc.annotation_summary().expect("summary");
        let listed: Vec<(AnnotationSummaryKind, &str)> = summary
            .items
            .iter()
            .map(|item| (item.kind, item.text.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (AnnotationSummaryKind::Underline, "Privacy"),
                (AnnotationSummaryKind::StrikeOut, "first"),
                (AnnotationSummaryKind::Squiggly, "PDF"),
            ]
        );
        ipc_contract::validate::Validate::validate(&summary).expect("valid");
    }

    #[test]
    fn an_annotation_summary_reads_a_turned_page_as_it_is_shown() {
        let mut doc = PdfDocument::from_bytes(&corpus("benign/rotated-page.pdf")).expect("open");
        let layer = doc.page_text(1, 10_000).expect("text");
        // As shown, the text of the turned page runs across it.
        let line = line_starting(&layer, "Page 2").clone();
        doc.add_highlights(
            &[HighlightMark {
                page: 1,
                quads: vec![line.quad],
            }],
            HighlightColor::Yellow,
        )
        .expect("highlight");
        // One note above the line at the right, one below it at the left: read top down.
        let (width, _) = doc.page_size(1).expect("size");
        let above = (line.quad.ul.y - 40.0).max(0.0);
        doc.add_note(
            1,
            Point {
                x: width - 40.0,
                y: above,
            },
            "above",
        )
        .expect("note above");
        doc.add_note(
            1,
            Point {
                x: 10.0,
                y: line.quad.ll.y + 40.0,
            },
            "below",
        )
        .expect("note below");

        let summary = doc.annotation_summary().expect("summary");
        let listed: Vec<(u32, &str)> = summary
            .items
            .iter()
            .map(|item| (item.page_index, item.text.as_str()))
            .collect();
        assert_eq!(
            listed,
            [(1, "above"), (1, line.text.as_str()), (1, "below")]
        );
    }

    #[test]
    fn summary_of_1000_annotations_has_matching_ids_and_measures_elapsed_time() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        for i in 0..1000 {
            let x = (i % 20) as f32 * 20.0 + 10.0;
            let y = (i / 20) as f32 * 12.0 + 10.0;
            doc.add_note(0, Point { x, y }, "note").expect("add note");
        }
        let page_annos = doc.page_annotations(0).expect("page annotations");
        assert_eq!(page_annos.len(), 1000);

        let start = std::time::Instant::now();
        let summary = doc.annotation_summary().expect("summary");
        let elapsed = start.elapsed();
        println!("[BENCHMARK] 1,000 annotations summary took: {:?}", elapsed);

        assert_eq!(summary.items.len(), 1000);
        assert!(!summary.truncated);

        for item in &summary.items {
            assert_ne!(item.id.0, 0);
            assert!(page_annos.iter().any(|pa| pa.id == item.id));
        }
    }

    #[test]
    fn annotations_are_changed_and_removed_with_what_points_to_them() {
        let mut doc = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        doc.set_highlight_color(0, AnnotationId(4), HighlightColor::Pink)
            .expect("color");
        assert_eq!(
            annotation(&doc, 0, 4).unwrap().color,
            Some(HighlightColor::Pink)
        );
        doc.set_note_text(0, AnnotationId(10), "Changed reply")
            .expect("text");
        assert_eq!(
            annotation(&doc, 0, 5).unwrap().replies[0].text,
            "Changed reply"
        );
        // Only a highlighter mark has a color, only a note a text; links, fields and pop-ups are
        // not annotations the app edits.
        for wrong in [
            doc.set_highlight_color(0, AnnotationId(5), HighlightColor::Blue),
            doc.set_note_text(0, AnnotationId(4), "no"),
            doc.delete_annotation(0, AnnotationId(6)),
            doc.delete_annotation(0, AnnotationId(8)),
            doc.delete_annotation(0, AnnotationId(9)),
            doc.delete_annotation(0, AnnotationId(99)),
        ] {
            assert!(
                matches!(wrong, Err(EngineError::InvalidEdit(_))),
                "{wrong:?}"
            );
        }

        // The note goes with its pop-up and its entire same-page reply thread (ADR 0035 Option 3A).
        doc.delete_annotation(0, AnnotationId(5)).expect("delete");
        doc.delete_annotation(0, AnnotationId(7)).expect("delete");
        assert_eq!(
            doc.page_annotations(0)
                .expect("annotations")
                .iter()
                .map(|annotation| annotation.id.0)
                .collect::<Vec<_>>(),
            [4]
        );
        let (bytes, _) = saved(&doc);
        assert!(!contains(&bytes, b"Existing"));
        assert!(!contains(&bytes, b"Changed reply"));
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let dictionaries = every_dictionary(&reopened.doc);
        let says = |dict: &PdfObject, text: &str| {
            dict.get_dict("Contents")
                .ok()
                .flatten()
                .is_some_and(|contents| contents.as_string().ok().as_deref() == Some(text))
        };
        assert!(
            !dictionaries
                .iter()
                .any(|dict| says(dict, "Existing  note\ttext"))
        );
        assert!(!dictionaries.iter().any(|dict| says(dict, "Changed reply")));
        let subtype = |dict: &PdfObject| {
            dict.get_dict("Subtype")
                .ok()
                .flatten()
                .and_then(|name| name.as_name().ok())
        };
        assert!(
            !dictionaries
                .iter()
                .any(|dict| subtype(dict) == Some(b"Popup".to_vec()))
        );
        assert!(
            !dictionaries
                .iter()
                .any(|dict| subtype(dict) == Some(b"Square".to_vec()))
        );
    }

    fn form() -> PdfDocument {
        PdfDocument::from_bytes(&corpus("benign/form-fields.pdf")).expect("open")
    }

    /// The field named `label` (its tooltip, or its name) among the page's, in the order listed.
    fn fields_named(doc: &PdfDocument, label: &str) -> Vec<FormField> {
        doc.page_fields(0)
            .expect("fields")
            .into_iter()
            .filter(|field| field.label.as_deref() == Some(label))
            .collect()
    }

    fn only(doc: &PdfDocument, label: &str) -> FormField {
        let [field] = &fields_named(doc, label)[..] else {
            panic!("one field named {label}")
        };
        field.clone()
    }

    fn set(doc: &mut PdfDocument, label: &str, value: &str) -> Result<(), EngineError> {
        let field = only(doc, label);
        doc.set_field_value(0, field.id, value)
    }

    #[test]
    fn lists_a_pages_form_fields_with_what_the_page_needs_to_fill_them() {
        let doc = form();
        let fields = doc.page_fields(0).expect("fields");
        let kinds: Vec<FieldKind> = fields.iter().map(|field| field.kind).collect();
        assert_eq!(
            kinds,
            [
                FieldKind::Text,
                FieldKind::Text,
                FieldKind::Text,
                FieldKind::Checkbox,
                FieldKind::Radio,
                FieldKind::Radio,
                FieldKind::Radio,
                FieldKind::Combo,
                FieldKind::List,
                FieldKind::Text,
                FieldKind::Text,
            ]
        );
        let name = only(&doc, "Your name");
        assert_eq!(name.value, "Jane Q. Public");
        assert!(!name.read_only && !name.required && !name.multiline && name.max_len.is_none());
        // Page space, origin at the top left: [72 650 300 674] on a 792-point page.
        assert_eq!(
            name.rect,
            Rect {
                x0: 72.0,
                y0: 118.0,
                x1: 300.0,
                y1: 142.0
            }
        );
        assert!(only(&doc, "Notes").multiline);
        assert_eq!(
            only(&doc, "Code of at most five characters").max_len,
            Some(5)
        );
        assert!(only(&doc, "Required").required);
        // A field without a tooltip is called by its name.
        let locked = only(&doc, "locked");
        assert!(locked.read_only);
        assert_eq!(locked.value, "Locked value");

        let agree = only(&doc, "I agree");
        assert_eq!(
            (agree.value.as_str(), agree.on_value.as_deref()),
            ("Off", Some("Yes"))
        );
        let sizes = fields_named(&doc, "Size");
        let on: Vec<_> = sizes
            .iter()
            .map(|field| field.on_value.clone().unwrap())
            .collect();
        assert_eq!(on, ["Small", "Medium", "Large"]);
        assert!(sizes.iter().all(|field| field.value == "Off"));
        // The buttons of a group have the group's own number; any other field is its own group.
        assert!(sizes.iter().all(|field| field.group == sizes[0].group));
        assert!(sizes.iter().all(|field| field.group != field.id));
        assert_eq!(name.group, name.id);
        assert_ne!(name.group, agree.group);

        let country = only(&doc, "Country");
        assert_eq!(country.value, "TW");
        assert_eq!(
            country.options,
            [("TW", "Taiwan"), ("JP", "Japan"), ("US", "United States")].map(|(value, label)| {
                FieldOption {
                    value: value.to_owned(),
                    label: label.to_owned(),
                }
            })
        );
        assert!(!country.editable);
        let fruit = only(&doc, "Fruit");
        assert_eq!(fruit.value, "banana");
        assert_eq!(fruit.options.len(), 3);
        assert!(fields.iter().all(|field| !field.has_script));
        assert!(matches!(
            doc.page_fields(1),
            Err(EngineError::PageOutOfRange(1))
        ));
    }

    #[test]
    fn fields_are_filled_in_and_the_values_are_in_the_saved_file() {
        let mut doc = form();
        set(&mut doc, "Your name", "林 小明").expect("text");
        set(&mut doc, "Notes", "one\n  two").expect("several lines");
        set(&mut doc, "Code of at most five characters", "AB12Z").expect("limit");
        set(&mut doc, "I agree", "Yes").expect("check");
        set(&mut doc, "Country", "JP").expect("combo");
        set(&mut doc, "Fruit", "cherry").expect("list");
        // A radio button takes the whole group with it.
        let sizes = fields_named(&doc, "Size");
        doc.set_field_value(0, sizes[1].id, "Medium")
            .expect("radio");
        let states = |doc: &PdfDocument| -> Vec<String> {
            fields_named(doc, "Size")
                .into_iter()
                .map(|field| field.value)
                .collect()
        };
        assert_eq!(states(&doc), ["Off", "Medium", "Off"]);
        doc.set_field_value(0, sizes[2].id, "Large").expect("radio");
        assert_eq!(states(&doc), ["Off", "Off", "Large"]);

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        assert_eq!(only(&reopened, "Your name").value, "林 小明");
        assert_eq!(only(&reopened, "Notes").value, "one\n  two");
        assert_eq!(
            only(&reopened, "Code of at most five characters").value,
            "AB12Z"
        );
        assert_eq!(only(&reopened, "I agree").value, "Yes");
        assert_eq!(only(&reopened, "Country").value, "JP");
        assert_eq!(only(&reopened, "Fruit").value, "cherry");
        assert_eq!(states(&reopened), ["Off", "Off", "Large"]);
        // The value of a button is a name, as other readers expect (MuPDF writes a text).
        let agree = every_dictionary(&reopened.doc)
            .into_iter()
            .find(|dict| {
                dict.get_dict("T")
                    .ok()
                    .flatten()
                    .is_some_and(|name| name.as_string().ok().as_deref() == Some("agree"))
            })
            .expect("the check box");
        assert!(agree.get_dict("V").unwrap().unwrap().is_name().unwrap());

        // A check box goes off again.
        let mut again = PdfDocument::from_bytes(&bytes).expect("reopen");
        set(&mut again, "I agree", "Off").expect("uncheck");
        assert_eq!(only(&again, "I agree").value, "Off");
        // And a field is cleared.
        set(&mut again, "Your name", "").expect("clear");
        assert_eq!(only(&again, "Your name").value, "");
    }

    #[test]
    fn what_a_field_cannot_have_is_refused_and_changes_nothing() {
        let mut doc = form();
        let before = doc.page_fields(0).expect("fields");
        let name = only(&doc, "Your name");
        let sizes = fields_named(&doc, "Size");
        let code = "Code of at most five characters";
        for (label, value) in [
            ("locked", "other"),
            (code, "six 6!"),
            ("Your name", "two\nlines"),
            ("Country", "FR"),
            ("Fruit", "kiwi"),
            ("I agree", "Maybe"),
        ] {
            assert!(
                matches!(
                    set(&mut doc, label, value),
                    Err(EngineError::InvalidEdit(_))
                ),
                "{label}: {value}"
            );
        }
        // A radio button is only turned on, and the field must be on the page.
        assert!(matches!(
            doc.set_field_value(0, sizes[0].id, "Off"),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.set_field_value(0, sizes[0].id, "Large"),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.set_field_value(0, FieldId(9_999), "x"),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.set_field_value(3, name.id, "x"),
            Err(EngineError::PageOutOfRange(3))
        ));
        assert_eq!(doc.page_fields(0).expect("fields"), before);
    }

    #[test]
    fn a_document_knows_whether_it_has_a_form() {
        let has_form = |name: &str| {
            PdfDocument::from_bytes(&corpus(name))
                .expect("open")
                .has_form()
        };
        assert!(form().has_form());
        assert!(has_form("malicious/field-aa.pdf"));
        assert!(!has_form("benign/single-page.pdf"));
        let mut flattened = form();
        flattened.flatten_form().expect("flatten");
        assert!(!flattened.has_form());
    }

    #[test]
    fn scripts_are_noticed_and_never_run() {
        // /AA keystroke and format scripts: the field is filled in, and the scripts did nothing.
        let mut doc = PdfDocument::from_bytes(&corpus("malicious/field-aa.pdf")).expect("open");
        let [field] = &doc.page_fields(0).expect("fields")[..] else {
            panic!("one field")
        };
        assert!(field.has_script);
        let id = field.id;
        doc.set_field_value(0, id, "12.5").expect("set");
        assert_eq!(doc.page_fields(0).expect("fields")[0].value, "12.5");
        // The sample of fields without scripts says so.
        assert!(
            form()
                .page_fields(0)
                .expect("fields")
                .iter()
                .all(|field| !field.has_script)
        );
    }

    #[test]
    fn flattening_turns_the_fields_into_page_content() {
        let mut doc = form();
        set(&mut doc, "Your name", "Flattened Name").expect("set");
        doc.flatten_form().expect("flatten");
        assert!(doc.page_fields(0).expect("fields").is_empty());
        let (bytes, _) = saved(&doc);
        assert!(!contains(&bytes, b"AcroForm"));
        assert!(!contains(&bytes, b"/FT"));
        assert!(!contains(&bytes, b"/Widget"));
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        assert!(reopened.page_fields(0).expect("fields").is_empty());
        // What the fields showed is on the page now, where the text can be found.
        let text: Vec<String> = reopened
            .page_text(0, 10_000)
            .expect("text")
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert!(
            text.iter().any(|line| line.contains("Flattened Name")),
            "{text:?}"
        );
        assert!(
            text.iter().any(|line| line.contains("Locked value")),
            "{text:?}"
        );
        // A signed document keeps its fields: flattening would make its signatures worthless.
        let mut signed = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).expect("open");
        assert!(matches!(
            signed.flatten_form(),
            Err(EngineError::InvalidEdit(_))
        ));
    }

    #[test]
    fn resetting_a_form_restores_valid_defaults_and_clears_the_rest() {
        fn state_streams(doc_bytes: &mut Vec<String>, on: &str) -> (usize, usize) {
            let mark = doc_bytes.len() + 1;
            doc_bytes.push(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 18 18] /Length 22 >>
stream
q 0 g 4 4 10 10 re f Q
endstream"
                    .to_owned(),
            );
            let blank = doc_bytes.len() + 1;
            doc_bytes.push(
                "<< /Type /XObject /Subtype /Form /BBox [0 0 18 18] /Length 0 >>
stream

endstream"
                    .to_owned(),
            );
            let _ = on;
            (mark, blank)
        }

        // Build a 2-page form PDF covering all field kinds, with & without /DV, inherited /DV,
        // deep /Parent (> MAX_FIELD_DEPTH), read-only, hidden, push button, and signature.
        let mut objs: Vec<String> = vec![
            // 1: Catalog
            "<< /Type /Catalog /Pages 2 0 R /AcroForm 3 0 R >>".to_owned(),
            // 2: Pages
            "<< /Type /Pages /Kids [4 0 R 5 0 R] /Count 2 >>".to_owned(),
            // 3: AcroForm (filled below)
            String::new(),
            // 4: Page 0 (annots filled below)
            String::new(),
            // 5: Page 1 (annots filled below)
            String::new(),
            // 6: Helvetica font
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"
                .to_owned(),
        ];
        let (cb_yes_on, cb_yes_off) = state_streams(&mut objs, "Yes");
        let (cb_no_on, cb_no_off) = state_streams(&mut objs, "On");
        let (r1_a_on, r1_a_off) = state_streams(&mut objs, "A");
        let (r1_b_on, r1_b_off) = state_streams(&mut objs, "B");
        let (r2_x_on, r2_x_off) = state_streams(&mut objs, "X");
        let (r2_y_on, r2_y_off) = state_streams(&mut objs, "Y");

        let add = |objs: &mut Vec<String>, body: String| -> usize {
            objs.push(body);
            objs.len()
        };

        // Page 0 fields:
        let txt_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (txt_dv) /Rect [72 700 200 724] /F 4 /P 4 0 R /DV (Default Name) /V (Edited Name) >>".to_owned(),
        );
        let txt_no_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (txt_no_dv) /Rect [72 660 200 684] /F 4 /P 4 0 R /V (Edited Text) >>".to_owned(),
        );
        let txt_multi = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 4096 /T (txt_multi) /Rect [72 600 200 650] /F 4 /P 4 0 R /DV (Line 1\nLine 2) /V (Changed) >>".to_owned(),
        );
        let cb_dv = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Btn /T (cb_dv) /Rect [72 560 90 578] /F 4 /P 4 0 R /DV /Yes /V /Off /AP << /N << /Yes {cb_yes_on} 0 R /Off {cb_yes_off} 0 R >> >> /AS /Off >>"
            ),
        );
        let cb_no_dv = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Btn /T (cb_no_dv) /Rect [72 530 90 548] /F 4 /P 4 0 R /V /On /AP << /N << /On {cb_no_on} 0 R /Off {cb_no_off} 0 R >> >> /AS /On >>"
            ),
        );
        // Radio group 1 with /DV /B, currently /A
        let r1_parent = objs.len() + 1;
        objs.push(String::new());
        let r1_a = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {r1_parent} 0 R /Rect [72 490 90 508] /F 4 /P 4 0 R /AP << /N << /A {r1_a_on} 0 R /Off {r1_a_off} 0 R >> >> /AS /A >>"
            ),
        );
        let r1_b = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {r1_parent} 0 R /Rect [110 490 128 508] /F 4 /P 4 0 R /AP << /N << /B {r1_b_on} 0 R /Off {r1_b_off} 0 R >> >> /AS /Off >>"
            ),
        );
        objs[r1_parent - 1] = format!(
            "<< /FT /Btn /Ff 32768 /T (radio_dv) /DV /B /V /A /Kids [{r1_a} 0 R {r1_b} 0 R] >>"
        );

        // Radio group 2 with NO /DV, currently /Y
        let r2_parent = objs.len() + 1;
        objs.push(String::new());
        let r2_x = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {r2_parent} 0 R /Rect [72 450 90 468] /F 4 /P 4 0 R /AP << /N << /X {r2_x_on} 0 R /Off {r2_x_off} 0 R >> >> /AS /Off >>"
            ),
        );
        let r2_y = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {r2_parent} 0 R /Rect [110 450 128 468] /F 4 /P 4 0 R /AP << /N << /Y {r2_y_on} 0 R /Off {r2_y_off} 0 R >> >> /AS /Y >>"
            ),
        );
        objs[r2_parent - 1] = format!(
            "<< /FT /Btn /Ff 32768 /T (radio_no_dv) /V /Y /Kids [{r2_x} 0 R {r2_y} 0 R] >>"
        );

        // Combo & List (with /DV and without /DV, plus editable combo)
        let combo_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (combo_dv) /Rect [72 400 200 424] /F 4 /P 4 0 R /Opt [[(TW) (Taiwan)] [(JP) (Japan)]] /DV (JP) /V (TW) >>".to_owned(),
        );
        let combo_no_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (combo_no_dv) /Rect [72 370 200 394] /F 4 /P 4 0 R /Opt [(one) (two)] /V (two) >>".to_owned(),
        );
        let combo_edit = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 393216 /T (combo_edit) /Rect [72 340 200 364] /F 4 /P 4 0 R /Opt [(a) (b)] /DV (custom) /V (typed) >>".to_owned(),
        );
        let list_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (list_dv) /Rect [72 280 200 330] /F 4 /P 4 0 R /Opt [(apple) (banana)] /DV (apple) /V (banana) >>".to_owned(),
        );
        let list_no_dv = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (list_no_dv) /Rect [72 220 200 270] /F 4 /P 4 0 R /Opt [(red) (blue)] /V (red) >>".to_owned(),
        );

        // Read-only (kept untouched), hidden (/F 2, untouched), push button, signature field:
        let ro_field = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 1 /T (ro_field) /Rect [72 180 200 204] /F 4 /P 4 0 R /DV (Default) /V (Keep Me) >>".to_owned(),
        );
        let hidden_field = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (hidden_field) /Rect [72 150 200 174] /F 2 /P 4 0 R /V (Secret Hidden) >>".to_owned(),
        );
        let push_btn = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (push_btn) /Rect [72 120 140 140] /F 4 /P 4 0 R >>".to_owned(),
        );
        let sig_field = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig_field) /Rect [72 80 200 110] /F 4 /P 4 0 R >>".to_owned(),
        );

        // Page 1 fields: inherited /DV from parent (both split widget and sub-field), too-deep /Parent (> 64 levels), and plain field without /DV
        let inh_parent = objs.len() + 1;
        objs.push(String::new());
        let inh_child = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /Parent {inh_parent} 0 R /Rect [72 700 200 724] /F 4 /P 5 0 R >>"
            ),
        );
        objs[inh_parent - 1] = format!(
            "<< /FT /Tx /T (inh_parent) /DV (Inherited Default) /V (Overwritten) /Kids [{inh_child} 0 R] >>"
        );
        let inh_sub_parent = add(
            &mut objs,
            "<< /FT /Tx /T (inh_group) /DV (Group Default) >>".to_owned(),
        );
        let inh_sub = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /T (inh_sub) /Parent {inh_sub_parent} 0 R /Rect [72 680 200 698] /F 4 /P 5 0 R /V (Overwritten Sub) >>"
            ),
        );

        // 66-level /Parent chain with /DV at the root (exceeds MAX_FIELD_DEPTH = 64 -> must be cut off and cleared)
        let deep_root = add(
            &mut objs,
            "<< /FT /Tx /T (deep_root) /DV (Too Deep) >>".to_owned(),
        );
        let mut prev = deep_root;
        for _ in 0..65 {
            prev = add(&mut objs, format!("<< /Parent {prev} 0 R >>"));
        }
        let deep_leaf = add(
            &mut objs,
            format!(
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (deep_leaf) /Parent {prev} 0 R /Rect [72 660 200 684] /F 4 /P 5 0 R /V (Stale) >>"
            ),
        );
        let p2_clear = add(
            &mut objs,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (p2_clear) /Rect [72 620 200 644] /F 4 /P 5 0 R /V (Page 2 Value) >>".to_owned(),
        );

        let p0_annots = [
            txt_dv,
            txt_no_dv,
            txt_multi,
            cb_dv,
            cb_no_dv,
            r1_a,
            r1_b,
            r2_x,
            r2_y,
            combo_dv,
            combo_no_dv,
            combo_edit,
            list_dv,
            list_no_dv,
            ro_field,
            hidden_field,
            push_btn,
            sig_field,
        ];
        let p1_annots = [inh_child, inh_sub, deep_leaf, p2_clear];
        let top_fields = [
            txt_dv,
            txt_no_dv,
            txt_multi,
            cb_dv,
            cb_no_dv,
            r1_parent,
            r2_parent,
            combo_dv,
            combo_no_dv,
            combo_edit,
            list_dv,
            list_no_dv,
            ro_field,
            hidden_field,
            push_btn,
            sig_field,
            inh_parent,
            inh_sub,
            deep_leaf,
            p2_clear,
        ];
        objs[2] = format!(
            "<< /Fields [{}] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >>",
            top_fields
                .iter()
                .map(|n| format!("{n} 0 R"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        objs[3] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] >>",
            p0_annots
                .iter()
                .map(|n| format!("{n} 0 R"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        objs[4] = format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [{}] >>",
            p1_annots
                .iter()
                .map(|n| format!("{n} 0 R"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let obj_refs: Vec<&str> = objs.iter().map(String::as_str).collect();
        let pdf = build_pdf(&obj_refs);
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");

        // SetFieldValue must STILL refuse "Off" on a radio button.
        assert!(matches!(
            doc.set_field_value(0, FieldId(r2_x as u32), "Off"),
            Err(EngineError::InvalidEdit(_))
        ));

        doc.reset_form().expect("reset form");

        let by_id = |doc: &PdfDocument, page: u32, id: usize| -> String {
            doc.page_fields(page)
                .expect("fields")
                .into_iter()
                .find(|f| f.id == FieldId(id as u32))
                .unwrap_or_else(|| panic!("field {id} on page {page}"))
                .value
        };
        assert_eq!(by_id(&doc, 0, txt_dv), "Default Name");
        assert_eq!(by_id(&doc, 0, txt_no_dv), "");
        assert_eq!(by_id(&doc, 0, txt_multi), "Line 1\nLine 2");
        assert_eq!(by_id(&doc, 0, cb_dv), "Yes");
        assert_eq!(by_id(&doc, 0, cb_no_dv), "Off");
        assert_eq!(by_id(&doc, 0, r1_a), "Off");
        assert_eq!(by_id(&doc, 0, r1_b), "B");
        assert_eq!(by_id(&doc, 0, r2_x), "Off");
        assert_eq!(by_id(&doc, 0, r2_y), "Off");
        assert_eq!(by_id(&doc, 0, combo_dv), "JP");
        assert_eq!(by_id(&doc, 0, combo_no_dv), "");
        assert_eq!(by_id(&doc, 0, combo_edit), "custom");
        assert_eq!(by_id(&doc, 0, list_dv), "apple");
        assert_eq!(by_id(&doc, 0, list_no_dv), "");
        assert_eq!(by_id(&doc, 0, ro_field), "Keep Me");
        assert_eq!(by_id(&doc, 1, inh_child), "Inherited Default");
        assert_eq!(by_id(&doc, 1, inh_sub), "Group Default");
        assert_eq!(by_id(&doc, 1, deep_leaf), "");
        assert_eq!(by_id(&doc, 1, p2_clear), "");

        // Save and reopen: values and untouched hidden field persist.
        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        assert_eq!(by_id(&reopened, 0, txt_dv), "Default Name");
        assert_eq!(by_id(&reopened, 0, txt_no_dv), "");
        assert_eq!(by_id(&reopened, 0, cb_dv), "Yes");
        assert_eq!(by_id(&reopened, 0, r1_a), "Off");
        assert_eq!(by_id(&reopened, 0, r1_b), "B");
        assert_eq!(by_id(&reopened, 0, r2_x), "Off");
        assert_eq!(by_id(&reopened, 0, r2_y), "Off");
        assert_eq!(by_id(&reopened, 0, combo_dv), "JP");
        assert_eq!(by_id(&reopened, 0, list_no_dv), "");
        assert_eq!(by_id(&reopened, 0, ro_field), "Keep Me");
        assert_eq!(by_id(&reopened, 1, inh_child), "Inherited Default");
        assert_eq!(by_id(&reopened, 1, inh_sub), "Group Default");
        assert_eq!(by_id(&reopened, 1, deep_leaf), "");
        assert_eq!(by_id(&reopened, 1, p2_clear), "");
        let hidden = every_dictionary(&reopened.doc)
            .into_iter()
            .find(|d| {
                d.get_dict("T")
                    .ok()
                    .flatten()
                    .and_then(|t| t.as_string().ok())
                    .as_deref()
                    == Some("hidden_field")
            })
            .expect("hidden field stays");
        assert_eq!(
            hidden.get_dict("V").unwrap().unwrap().as_string().unwrap(),
            "Secret Hidden"
        );
        // Radio group 2 /V is /Off (name).
        let r2_dict = every_dictionary(&reopened.doc)
            .into_iter()
            .find(|d| {
                d.get_dict("T")
                    .ok()
                    .flatten()
                    .and_then(|t| t.as_string().ok())
                    .as_deref()
                    == Some("radio_no_dv")
            })
            .expect("radio_no_dv");
        assert_eq!(
            r2_dict.get_dict("V").unwrap().unwrap().as_name().unwrap(),
            b"Off"
        );
    }

    #[test]
    fn invalid_default_values_are_rejected_and_cleared_instead() {
        let too_long_bytes = "x".repeat(ipc_contract::limits::MAX_FIELD_VALUE_BYTES as usize + 1);
        let mark = 16;
        let blank = 17;
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 12 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R 11 0 R 13 0 R 14 0 R] >>",
            // 4: exceeds MaxLen
            "<< /Type /Annot /Subtype /Widget /FT /Tx /MaxLen 5 /T (max_len) /Rect [72 700 200 724] /F 4 /P 3 0 R /DV (123456) /V (12345) >>",
            // 5: newline in single-line text field
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (single_line) /Rect [72 660 200 684] /F 4 /P 3 0 R /DV (two\\nlines) /V (one line) >>",
            // 6: invisible bidi override U+202E (UTF-16BE FEFF 0061 202E 0062)
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (bidi_dv) /Rect [72 620 200 644] /F 4 /P 3 0 R /DV <FEFF0061202E0062> /V (ok) >>",
            // 7: ASCII control character 0x07
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (ctrl_dv) /Rect [72 580 200 604] /F 4 /P 3 0 R /DV (bad\\007) /V (ok) >>",
            // 8: exceeds MAX_FIELD_VALUE_BYTES
            &format!(
                "<< /Type /Annot /Subtype /Widget /FT /Tx /T (huge_dv) /Rect [72 540 200 564] /F 4 /P 3 0 R /DV ({too_long_bytes}) /V (ok) >>"
            ),
            // 9: non-editable combo with /DV not in /Opt
            "<< /Type /Annot /Subtype /Widget /FT /Ch /Ff 131072 /T (bad_combo) /Rect [72 500 200 524] /F 4 /P 3 0 R /Opt [(TW) (JP)] /DV (FR) /V (TW) >>",
            // 10: list with /DV not in /Opt
            "<< /Type /Annot /Subtype /Widget /FT /Ch /T (bad_list) /Rect [72 440 200 490] /F 4 /P 3 0 R /Opt [(apple) (banana)] /DV (kiwi) /V (apple) >>",
            // 11: checkbox with /DV not on_value or Off
            "<< /Type /Annot /Subtype /Widget /FT /Btn /T (bad_cb) /Rect [72 400 90 418] /F 4 /P 3 0 R /DV /Maybe /V /Yes /AP << /N << /Yes 16 0 R /Off 17 0 R >> >> /AS /Yes >>",
            // 12: radio group with /DV not matching any button
            "<< /FT /Btn /Ff 32768 /T (bad_radio) /DV /Large /V /Small /Kids [13 0 R 14 0 R] >>",
            // 13, 14: radio buttons
            "<< /Type /Annot /Subtype /Widget /Parent 12 0 R /Rect [72 360 90 378] /F 4 /P 3 0 R /AP << /N << /Small 16 0 R /Off 17 0 R >> >> /AS /Small >>",
            "<< /Type /Annot /Subtype /Widget /Parent 12 0 R /Rect [110 360 128 378] /F 4 /P 3 0 R /AP << /N << /Medium 16 0 R /Off 17 0 R >> >> /AS /Off >>",
            // 15: unused padding so stream numbers are 16 and 17
            "<< >>",
            // 16, 17: appearance streams
            "<< /Type /XObject /Subtype /Form /BBox [0 0 18 18] /Length 22 >>\nstream\nq 0 g 4 4 10 10 re f Q\nendstream",
            "<< /Type /XObject /Subtype /Form /BBox [0 0 18 18] /Length 0 >>\nstream\n\nendstream",
        ]);
        let _ = (mark, blank);
        let mut doc = PdfDocument::from_bytes(&pdf).expect("open");
        doc.reset_form().expect("reset");
        let fields = doc.page_fields(0).expect("fields");
        for field in fields {
            let expected = match field.kind {
                FieldKind::Checkbox | FieldKind::Radio => "Off",
                FieldKind::Text | FieldKind::Combo | FieldKind::List => "",
            };
            assert_eq!(field.value, expected, "field {:?} must clear", field.label);
        }
    }

    #[test]
    fn resetting_a_form_succeeds_on_a_signed_document_like_set_field_value() {
        let mut signed = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).expect("open");
        assert!(signed.is_signed());
        assert!(signed.reset_form().is_ok());
    }

    /// Builds a 1-page PDF with a password text field (`/Ff` bit 14 = 8192), a password field
    /// inheriting `/Ff` from `/Parent`, and a regular text field, optionally giving the first
    /// password field an existing `/V` (as written by another program) and `/DV`.
    fn password_form_pdf(existing_password_value: Option<&str>) -> Vec<u8> {
        let existing_v = existing_password_value
            .map(|value| format!(" /V ({value}) /DV (DefaultSecret)"))
            .unwrap_or_default();
        let secret_obj = format!(
            "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 8192 /T (secret) /TU (Password) /Rect [72 650 300 674] /F 4 /P 3 0 R{existing_v} >>"
        );
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 7 0 R] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 8 0 R] >>",
            &secret_obj,
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (plain) /TU (Plain text) /Rect [72 600 300 624] /F 4 /P 3 0 R >>",
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
            "<< /FT /Tx /Ff 8192 /T (inherited_secret) /TU (Inherited password) /Kids [8 0 R] >>",
            "<< /Type /Annot /Subtype /Widget /Parent 7 0 R /Rect [72 550 300 574] /F 4 /P 3 0 R >>",
        ])
    }

    fn saved_uncompressed(doc: &PdfDocument) -> Vec<u8> {
        let mut options = PdfWriteOptions::default();
        options.set_compress(false);
        options.set_garbage(true);
        let mut out = Vec::new();
        doc.doc
            .write_to_with_options(&mut out, options)
            .expect("save uncompressed");
        out
    }

    /// Strips the `/ID [...]` entry from the last trailer dictionary when present so two saves of
    /// the same document can be compared byte-for-byte.
    fn strip_trailer_id(pdf: &[u8]) -> Vec<u8> {
        let Some(trailer_pos) = pdf
            .windows(b"trailer".len())
            .rposition(|window| window == b"trailer")
        else {
            return pdf.to_vec();
        };
        let after = &pdf[trailer_pos..];
        let Some(id_rel) = after
            .windows(b"/ID".len())
            .position(|window| window == b"/ID")
        else {
            return pdf.to_vec();
        };
        let id_start = trailer_pos + id_rel;
        let close_rel = pdf[id_start..]
            .iter()
            .position(|&byte| byte == b']')
            .expect("closing ] of /ID");
        let id_end = id_start + close_rel + 1;
        let mut out = Vec::with_capacity(pdf.len() - (id_end - id_start));
        out.extend_from_slice(&pdf[..id_start]);
        out.extend_from_slice(&pdf[id_end..]);
        out
    }

    #[test]
    fn password_field_value_is_never_written_to_the_saved_file() {
        let mut doc = PdfDocument::from_bytes(&password_form_pdf(None)).expect("open");
        let fields = doc.page_fields(0).expect("fields");
        let secret = fields
            .iter()
            .find(|field| field.label.as_deref() == Some("Password"))
            .expect("password field");
        let inherited = fields
            .iter()
            .find(|field| field.label.as_deref() == Some("Inherited password"))
            .expect("inherited password field");
        let plain = fields
            .iter()
            .find(|field| field.label.as_deref() == Some("Plain text"))
            .expect("plain field");
        assert!(secret.password);
        assert!(inherited.password);
        assert!(!plain.password);

        let before_bytes = strip_trailer_id(&saved_uncompressed(&doc));

        // Direct and inherited password fields must both be refused with InvalidEdit.
        assert!(matches!(
            doc.set_field_value(0, secret.id, "Pass123"),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.set_field_value(0, inherited.id, "Pass456"),
            Err(EngineError::InvalidEdit(_))
        ));

        // Refused edits leave the saved document unchanged (ignoring trailer /ID).
        let after_refusal_bytes = strip_trailer_id(&saved_uncompressed(&doc));
        assert_eq!(before_bytes, after_refusal_bytes);

        // Regular text fields continue to work as before.
        doc.set_field_value(0, plain.id, "Regular value")
            .expect("regular text field");
        let saved_bytes = saved_uncompressed(&doc);
        assert!(!contains(&saved_bytes, b"Pass123"));
        assert!(!contains(&saved_bytes, b"Pass456"));
        assert!(contains(&saved_bytes, b"Regular value"));

        let reopened = PdfDocument::from_bytes(&saved_bytes).expect("reopen");
        let reopened_fields = reopened.page_fields(0).expect("fields");
        assert_eq!(
            reopened_fields
                .iter()
                .find(|field| field.id == secret.id)
                .unwrap()
                .value,
            ""
        );
        assert_eq!(
            reopened_fields
                .iter()
                .find(|field| field.id == inherited.id)
                .unwrap()
                .value,
            ""
        );
        assert_eq!(
            reopened_fields
                .iter()
                .find(|field| field.id == plain.id)
                .unwrap()
                .value,
            "Regular value"
        );
    }

    #[test]
    fn saved_pdf_contains_no_password_field_value_after_fill_attempt() {
        let mut doc = PdfDocument::from_bytes(&password_form_pdf(None)).expect("open");
        let secret = doc
            .page_fields(0)
            .expect("fields")
            .into_iter()
            .find(|field| field.label.as_deref() == Some("Password"))
            .expect("password field");
        assert!(secret.password);
        let result = doc.set_field_value(0, secret.id, "Pass123");
        let saved_bytes = saved_uncompressed(&doc);
        assert!(
            !contains(&saved_bytes, b"Pass123"),
            "saved uncompressed PDF must not contain the password field value"
        );
        assert!(matches!(result, Err(EngineError::InvalidEdit(_))));
    }

    #[test]
    fn existing_password_field_value_in_file_is_not_deleted_or_modified() {
        let mut doc =
            PdfDocument::from_bytes(&password_form_pdf(Some("ExistingSecret"))).expect("open");
        let fields = doc.page_fields(0).expect("fields");
        let secret = fields
            .iter()
            .find(|field| field.label.as_deref() == Some("Password"))
            .expect("password field");
        let plain = fields
            .iter()
            .find(|field| field.label.as_deref() == Some("Plain text"))
            .expect("plain field");
        assert!(secret.password);
        assert_eq!(secret.value, "ExistingSecret");

        // set_field_value refuses and keeps the pre-existing value intact.
        assert!(matches!(
            doc.set_field_value(0, secret.id, "NewSecret"),
            Err(EngineError::InvalidEdit(_))
        ));
        // Filling a regular field and resetting the form clears the regular field without deleting
        // or modifying the pre-existing value (or writing /DV) of the password field.
        doc.set_field_value(0, plain.id, "Temporary").expect("fill");
        doc.reset_form().expect("reset form");

        let saved_bytes = saved_uncompressed(&doc);
        assert!(!contains(&saved_bytes, b"NewSecret"));
        let reopened = PdfDocument::from_bytes(&saved_bytes).expect("reopen");
        let reopened_fields = reopened.page_fields(0).expect("fields");
        assert_eq!(
            reopened_fields
                .iter()
                .find(|field| field.id == secret.id)
                .unwrap()
                .value,
            "ExistingSecret"
        );
        // Appearance was not regenerated with `/DV (DefaultSecret)` either.
        let secret_dict = every_dictionary(&reopened.doc)
            .into_iter()
            .find(|dict| {
                dict.get_dict("T")
                    .ok()
                    .flatten()
                    .and_then(|t| t.as_string().ok())
                    .as_deref()
                    == Some("secret")
            })
            .expect("secret widget");
        assert!(secret_dict.get_dict("AP").unwrap().is_none());
        assert_eq!(
            reopened_fields
                .iter()
                .find(|field| field.id == plain.id)
                .unwrap()
                .value,
            ""
        );
    }

    /// A form XObject drawing a `color` rectangle over its whole 100 x 100 box.
    fn solid_form(color: &str) -> String {
        let content = format!("{color} rg 0 0 100 100 re f");
        format!(
            "<< /Type /XObject /Subtype /Form /BBox [0 0 100 100] /Length {} >>
stream
{content}
endstream",
            content.len()
        )
    }

    #[test]
    fn a_page_is_drawn_with_its_annotations_and_form_fields() {
        // What a reader shows: the page, and over it what was added to it. A red square
        // annotation at (100, 100) to (200, 200) and a blue text field at (300, 100) to (400,
        // 200), page space, each with an appearance of its own.
        let pdf = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 6 0 R] >>",
            "<< /Type /Annot /Subtype /Square /Rect [100 592 200 692] /F 4 /AP << /N 5 0 R >> >>",
            &solid_form("1 0 0"),
            "<< /Type /Annot /Subtype /Widget /FT /Tx /T (box) /Rect [300 592 400 692] /F 4 /AP << /N 7 0 R >> >>",
            &solid_form("0 0 1"),
        ]);
        let doc = PdfDocument::from_bytes(&pdf).expect("open");
        let page = doc.render(0, 1.0, 0).expect("render");
        let at = |x: usize, y: usize| {
            let start = (y * page.width as usize + x) * 4;
            page.rgba[start..start + 3].to_vec()
        };
        assert_eq!(at(150, 150), [255, 0, 0], "the annotation");
        assert_eq!(at(350, 150), [0, 0, 255], "the form field");
        assert_eq!(at(250, 150), [255, 255, 255], "the page between them");
    }

    #[test]
    fn annotation_numbers_stay_the_same_through_saving_and_opening_again() {
        // Saving drops what nothing uses but does not renumber (garbage level 1): the numbers
        // the page was told stay true if the worker has to open the saved file again.
        let mut doc = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        doc.add_note(0, Point { x: 400.0, y: 400.0 }, "New note")
            .expect("note");
        doc.delete_annotation(0, AnnotationId(7)).expect("delete");
        let numbered = |doc: &PdfDocument| -> Vec<(u32, Option<String>, Vec<u32>)> {
            doc.page_annotations(0)
                .expect("annotations")
                .into_iter()
                .map(|annotation| {
                    let reply_ids = annotation.replies.iter().map(|r| r.id.0).collect();
                    (annotation.id.0, annotation.text, reply_ids)
                })
                .collect()
        };
        let before = numbered(&doc);
        assert!(before.len() >= 3, "{before:?}");
        assert_eq!(before[1].2, [10]);
        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        assert_eq!(numbered(&reopened), before);
    }

    /// The pages `pages` of `doc` as a document of their own, opened again.
    fn pages_of(doc: &PdfDocument, pages: &[u32]) -> (PdfDocument, Vec<u8>) {
        let mut out = Vec::new();
        doc.pages_copy(pages, &mut out).expect("copy");
        (PdfDocument::from_bytes(&out).expect("reopen"), out)
    }

    #[test]
    fn some_pages_are_a_document_of_their_own_in_the_order_of_the_document() {
        let doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        let (copy, bytes) = pages_of(&doc, &[3, 1, 2]);
        assert_eq!(copy.page_count().expect("count"), 3);
        // However they were named, they keep the order they have in the document.
        assert_eq!(page_titles(&copy), titles(&[2, 3, 4]));
        // Nothing of the other pages comes with them: not their text, not their size in bytes.
        for page in 0..3 {
            let found = copy.search_page(page, "needle", false, 10).expect("search");
            assert!(found.hits.is_empty());
        }
        assert!(bytes.len() < corpus("benign/multi-page-10.pdf").len());
        assert!(!bytes.windows(6).any(|window| window == b"needle"));
        // The open document is as it was.
        assert_eq!(doc.page_count().expect("count"), 10);
        assert_eq!(page_titles(&doc), titles(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        // The page that has the keyword, copied alone, has it.
        let (seven, _) = pages_of(&doc, &[6]);
        assert_eq!(
            seven
                .search_page(0, "needle", false, 10)
                .expect("search")
                .hits
                .len(),
            1
        );
    }

    #[test]
    fn the_pages_are_copied_as_they_are_now_edits_included() {
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        doc.delete_pages(&[0, 1]).expect("delete");
        doc.rotate_pages(&[0], 90).expect("rotate");
        let (copy, _) = pages_of(&doc, &[0, 1]);
        // What were pages 3 and 4, the first of them turned.
        assert_eq!(page_titles(&copy), titles(&[3, 4]));
        assert_eq!(copy.page_size(0).expect("size"), (792.0, 612.0));
        assert_eq!(copy.page_size(1).expect("size"), (612.0, 792.0));
    }

    #[test]
    fn a_page_keeps_its_size_and_what_was_added_to_it() {
        let doc = PdfDocument::from_bytes(&corpus("benign/mixed-page-sizes.pdf")).expect("open");
        let sizes: Vec<(f32, f32)> = (0..4)
            .map(|page| doc.page_size(page).expect("size"))
            .collect();
        let (copy, _) = pages_of(&doc, &[3, 0]);
        assert_eq!(copy.page_size(0).expect("size"), sizes[0]);
        assert_eq!(copy.page_size(1).expect("size"), sizes[3]);

        let annotated = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        let (copy, _) = pages_of(&annotated, &[0]);
        let copied_annots = copy.page_annotations(0).expect("annotations");
        let kinds: Vec<AnnotationKind> = copied_annots
            .iter()
            .map(|annotation| annotation.kind)
            .collect();
        assert_eq!(
            kinds,
            [
                AnnotationKind::Highlight,
                AnnotationKind::Note,
                AnnotationKind::Rectangle,
            ]
        );
        assert_eq!(copied_annots[1].replies.len(), 1);
        assert_eq!(copied_annots[1].replies[0].text, "A reply");
    }

    #[test]
    fn no_page_is_copied_that_is_not_there_or_twice_or_none_and_nothing_is_written() {
        let doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        for wrong in [vec![], vec![10], vec![1, 1], vec![0, 99]] {
            let mut out = Vec::new();
            assert!(doc.pages_copy(&wrong, &mut out).is_err(), "{wrong:?}");
            assert!(out.is_empty());
        }
        // An encrypted document is refused, as for the privacy export.
        let encrypted =
            PdfDocument::open(&corpus("benign/encrypted-aes256.pdf"), Some("user")).expect("open");
        let mut out = Vec::new();
        assert!(matches!(
            encrypted.pages_copy(&[0], &mut out),
            Err(EngineError::EncryptedCopy)
        ));
        assert!(out.is_empty());
    }

    /// The annotations of `subtype` that `doc` has, as dictionaries.
    fn annotation_dicts(doc: &PdfDocument, subtype: &str) -> Vec<PdfObject> {
        let name = |dict: &PdfObject, key: &str| {
            dict.get_dict(key)
                .ok()
                .flatten()
                .and_then(|value| value.as_name().ok())
        };
        every_dictionary(&doc.doc)
            .into_iter()
            .filter(|dict| {
                name(dict, "Type") == Some(b"Annot".to_vec())
                    && name(dict, "Subtype") == Some(subtype.as_bytes().to_vec())
            })
            .collect()
    }

    fn numbers(object: &PdfObject) -> Vec<f32> {
        (0..object.len().expect("length"))
            .map(|index| {
                object
                    .get_array(index as i32)
                    .expect("item")
                    .expect("present")
                    .as_float()
                    .expect("number")
            })
            .collect()
    }

    fn near(actual: f32, wanted: f32) -> bool {
        (actual - wanted).abs() < 0.6
    }

    fn rect_near(rect: Rect, wanted: Rect) -> bool {
        near(rect.x0, wanted.x0)
            && near(rect.y0, wanted.y0)
            && near(rect.x1, wanted.x1)
            && near(rect.y1, wanted.y1)
    }

    #[test]
    fn a_drawing_is_a_standard_ink_annotation_in_the_color_and_thickness_chosen() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let line = vec![
            Point { x: 100.0, y: 100.0 },
            Point { x: 150.0, y: 130.0 },
            Point { x: 200.0, y: 100.0 },
        ];
        let dot = vec![Point { x: 300.0, y: 300.0 }];
        doc.add_ink(0, &[line, dot], InkColor::Red, InkWidth::Thick)
            .expect("ink");
        // What does not fit changes nothing.
        for wrong in [vec![], vec![vec![]]] {
            assert!(
                doc.add_ink(0, &wrong, InkColor::Red, InkWidth::Thin)
                    .is_err()
            );
        }
        let one = vec![vec![Point { x: 1.0, y: 1.0 }]];
        assert!(matches!(
            doc.add_ink(5, &one, InkColor::Red, InkWidth::Thin),
            Err(EngineError::PageOutOfRange(5))
        ));

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let [drawing] = &reopened.page_annotations(0).expect("annotations")[..] else {
            panic!("one drawing");
        };
        assert_eq!(drawing.kind, AnnotationKind::Ink);
        // The points (100..300 each way) and the margin MuPDF leaves around a line this thick.
        let margin = 5.0 + 6.0;
        let wanted = Rect {
            x0: 100.0 - margin,
            y0: 100.0 - margin,
            x1: 300.0 + margin,
            y1: 300.0 + margin,
        };
        assert!(rect_near(drawing.rect, wanted), "{:?}", drawing.rect);

        // A standard annotation: the strokes, color and thickness, an appearance, no author.
        let [dict] = &annotation_dicts(&reopened, "Ink")[..] else {
            panic!("one dictionary");
        };
        let list = dict.get_dict("InkList").unwrap().expect("ink list");
        assert_eq!(list.len().unwrap(), 2);
        let first = numbers(&list.get_array(0).unwrap().unwrap());
        // The page is 792 points high; PDF space has its origin at the bottom left.
        assert_eq!(first, [100.0, 692.0, 150.0, 662.0, 200.0, 692.0]);
        assert_eq!(
            numbers(&list.get_array(1).unwrap().unwrap()),
            [300.0, 492.0]
        );
        let color = numbers(&dict.get_dict("C").unwrap().expect("color"));
        assert!(near(color[0], 0.85) && near(color[1], 0.1) && near(color[2], 0.1));
        let width = dict.get_dict("BS").unwrap().expect("border style");
        assert!(near(
            width
                .get_dict("W")
                .unwrap()
                .expect("width")
                .as_float()
                .unwrap(),
            5.0
        ));
        assert!(dict.get_dict("AP").unwrap().is_some());
        for key in ["T", "M", "CreationDate", "NM"] {
            assert!(dict.get_dict(key).unwrap().is_none(), "/{key} in {dict:?}");
        }
    }

    #[test]
    fn standard_stamps_have_the_name_appearance_and_color_readers_know() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let stamps = [
            (StampName::Approved, "Approved", "APPROVED"),
            (StampName::NotApproved, "NotApproved", "NOT APPROVED"),
            (StampName::Draft, "Draft", "DRAFT"),
            (StampName::Final, "Final", "FINAL"),
            (StampName::Confidential, "Confidential", "CONFIDENTIAL"),
            (StampName::ForComment, "ForComment", "FOR COMMENT"),
            (StampName::AsIs, "AsIs", "AS IS"),
            (StampName::TopSecret, "TopSecret", "TOP SECRET"),
        ];
        let place = |index: usize| Rect {
            x0: 50.0,
            y0: 50.0 + 60.0 * index as f32,
            x1: 240.0,
            y1: 100.0 + 60.0 * index as f32,
        };
        for (index, (stamp, _, _)) in stamps.iter().enumerate() {
            doc.add_stamp(0, place(index), *stamp).expect("stamp");
        }
        assert!(matches!(
            doc.add_stamp(9, place(0), StampName::Draft),
            Err(EngineError::PageOutOfRange(9))
        ));

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let listed = reopened.page_annotations(0).expect("annotations");
        assert_eq!(listed.len(), stamps.len());
        for (index, annotation) in listed.iter().enumerate() {
            assert_eq!(annotation.kind, AnnotationKind::Stamp);
            assert!(
                rect_near(annotation.rect, place(index)),
                "{:?}",
                annotation.rect
            );
        }
        let dicts = annotation_dicts(&reopened, "Stamp");
        assert_eq!(dicts.len(), stamps.len());
        for (_, name, text) in stamps {
            let dict = dicts
                .iter()
                .find(|dict| {
                    dict.get_dict("Name")
                        .unwrap()
                        .and_then(|n| n.as_name().ok())
                        == Some(name.as_bytes().to_vec())
                })
                .unwrap_or_else(|| panic!("no stamp named {name}"));
            // The appearance says it in English; no author, time or unique name.
            let appearance = dict.get_dict("AP").unwrap().expect("appearance");
            let content = appearance
                .get_dict("N")
                .unwrap()
                .expect("normal")
                .read_stream();
            let content = String::from_utf8_lossy(&content.expect("stream")).into_owned();
            assert!(content.contains(&format!("({text})")), "{name}: {content}");
            for key in ["T", "M", "CreationDate", "NM"] {
                assert!(dict.get_dict(key).unwrap().is_none(), "/{key} in {dict:?}");
            }
        }
        // Each has a color of its own kind: the approved one is green, the draft one red.
        let color = |wanted: &str| {
            let dict = dicts
                .iter()
                .find(|dict| {
                    dict.get_dict("Name")
                        .unwrap()
                        .and_then(|n| n.as_name().ok())
                        == Some(wanted.as_bytes().to_vec())
                })
                .expect("stamp");
            numbers(&dict.get_dict("C").unwrap().expect("color"))
        };
        assert!(color("Approved")[1] > color("Approved")[0]);
        assert!(color("Draft")[0] > color("Draft")[1]);
    }

    #[test]
    fn symbols_write_font_free_vector_appearances_and_round_trip_through_save() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let symbols = [
            (SymbolKind::Check, "PdfReaderSymbolCheck", InkColor::Green),
            (SymbolKind::Cross, "PdfReaderSymbolCross", InkColor::Red),
            (SymbolKind::Dot, "PdfReaderSymbolDot", InkColor::Blue),
        ];
        let place = |index: usize| Rect {
            x0: 60.0 + 40.0 * index as f32,
            y0: 120.0,
            x1: 76.0 + 40.0 * index as f32,
            y1: 136.0,
        };
        for (index, (sym, _, color)) in symbols.iter().enumerate() {
            doc.add_symbol(0, place(index), *sym, *color)
                .expect("add symbol");
        }

        // Invalid page, too-small rect, inverted rect, non-finite rect, and off-page rect are refused.
        assert!(matches!(
            doc.add_symbol(9, place(0), SymbolKind::Check, InkColor::Black),
            Err(EngineError::PageOutOfRange(9))
        ));
        for bad in [
            Rect {
                x0: 10.0,
                y0: 10.0,
                x1: 14.0,
                y1: 26.0,
            },
            Rect {
                x0: 50.0,
                y0: 10.0,
                x1: 10.0,
                y1: 26.0,
            },
            Rect {
                x0: f32::NAN,
                y0: 10.0,
                x1: 30.0,
                y1: 26.0,
            },
            Rect {
                x0: 700.0,
                y0: 10.0,
                x1: 720.0,
                y1: 26.0,
            },
            Rect {
                x0: -30.0,
                y0: 10.0,
                x1: -10.0,
                y1: 26.0,
            },
        ] {
            assert!(
                doc.add_symbol(0, bad, SymbolKind::Dot, InkColor::Black)
                    .is_err(),
                "bad rect {bad:?} should fail"
            );
        }

        let (bytes, _) = saved(&doc);
        let mut reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let listed = reopened.page_annotations(0).expect("annotations");
        assert_eq!(listed.len(), symbols.len());
        for (index, ((sym, _, color), annotation)) in symbols.iter().zip(listed.iter()).enumerate()
        {
            assert_eq!(annotation.kind, AnnotationKind::Symbol);
            assert_eq!(annotation.symbol, Some(*sym));
            assert_eq!(annotation.symbol_color, Some(*color));
            assert!(
                rect_near(annotation.rect, place(index)),
                "{:?}",
                annotation.rect
            );
        }

        // Listed in annotation summary as Symbol.
        let summary = reopened.annotation_summary().expect("summary");
        assert_eq!(summary.items.len(), symbols.len());
        assert!(
            summary
                .items
                .iter()
                .all(|item| item.kind == AnnotationSummaryKind::Symbol)
        );

        // Inspect raw Stamp dictionaries and /AP /N streams: no /Font, only vector paths & color,
        // and no /T, /M, /CreationDate, /NM.
        let dicts = annotation_dicts(&reopened, "Stamp");
        assert_eq!(dicts.len(), symbols.len());
        for (sym, name, _) in symbols {
            let dict = dicts
                .iter()
                .find(|dict| {
                    dict.get_dict("Name")
                        .unwrap()
                        .and_then(|n| n.as_name().ok())
                        == Some(name.as_bytes().to_vec())
                })
                .unwrap_or_else(|| panic!("no symbol named {name}"));
            for key in ["T", "M", "CreationDate", "NM"] {
                assert!(dict.get_dict(key).unwrap().is_none(), "/{key} in {dict:?}");
            }
            let ap = dict.get_dict("AP").unwrap().expect("AP");
            let form = ap.get_dict("N").unwrap().expect("N");
            let resources = form.get_dict("Resources").unwrap().expect("Resources");
            assert!(resources.get_dict("Font").unwrap().is_none(), "no /Font");
            assert!(
                resources.get_dict("XObject").unwrap().is_none(),
                "no /XObject"
            );
            let content =
                String::from_utf8_lossy(&form.read_stream().expect("stream")).into_owned();
            assert!(!content.contains("BT"), "{name}: {content}");
            assert!(!content.contains("Tf"), "{name}: {content}");
            assert!(!content.contains("Do"), "{name}: {content}");
            match sym {
                SymbolKind::Check | SymbolKind::Cross => {
                    assert!(content.contains("RG"), "{name}: {content}");
                    assert!(content.contains("1 J"), "{name}: {content}");
                    assert!(content.contains(" S "), "{name}: {content}");
                }
                SymbolKind::Dot => {
                    assert!(content.contains("rg"), "{name}: {content}");
                    assert_eq!(content.matches(" c ").count(), 4, "{name}: {content}");
                    assert!(content.contains("h f"), "{name}: {content}");
                }
            }
        }

        // Resizing a symbol redraws its /AP /N for the new size and scales stroke width.
        let check_id = listed[0].id;
        let resized = Rect {
            x0: 60.0,
            y0: 120.0,
            x1: 124.0,
            y1: 184.0,
        };
        reopened
            .set_annotation_rect(0, check_id, resized)
            .expect("resize");
        let after = annotation(&reopened, 0, check_id.0).expect("resized");
        assert_eq!(after.kind, AnnotationKind::Symbol);
        assert_eq!(after.symbol, Some(SymbolKind::Check));
        assert_eq!(after.symbol_color, Some(InkColor::Green));
        assert!(rect_near(after.rect, resized));
        let check_dict = annotation_dicts(&reopened, "Stamp")
            .into_iter()
            .find(|dict| {
                dict.get_dict("Name")
                    .unwrap()
                    .and_then(|n| n.as_name().ok())
                    == Some(b"PdfReaderSymbolCheck".to_vec())
            })
            .expect("check dict");
        let form = check_dict
            .get_dict("AP")
            .unwrap()
            .unwrap()
            .get_dict("N")
            .unwrap()
            .unwrap();
        let bbox = numbers(&form.get_dict("BBox").unwrap().unwrap());
        assert!(near(bbox[2], 64.0) && near(bbox[3], 64.0), "{bbox:?}");
        let content = String::from_utf8_lossy(&form.read_stream().unwrap()).into_owned();
        // 64 * 0.125 = 8.000 w (previously 2.000 w for 16x16)
        assert!(content.contains("8.000 w"), "{content}");
    }

    #[test]
    fn symbols_enforce_max_annotations_per_page() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let rect = Rect {
            x0: 50.0,
            y0: 50.0,
            x1: 66.0,
            y1: 66.0,
        };
        for _ in 0..ipc_contract::limits::MAX_ANNOTATIONS_PER_PAGE {
            doc.add_symbol(0, rect, SymbolKind::Dot, InkColor::Black)
                .expect("within limit");
        }
        assert!(matches!(
            doc.add_symbol(0, rect, SymbolKind::Dot, InkColor::Black),
            Err(EngineError::InvalidEdit(_))
        ));
    }

    /// The points of the first annotation of page 0, in page space.
    fn first_points(doc: &PdfDocument) -> Vec<Vec<(f32, f32)>> {
        let page = doc.pdf_page(0).expect("page");
        let annotation = page.annotations().next().expect("annotation");
        annotation
            .ink_list()
            .expect("ink list")
            .into_iter()
            .map(|stroke| stroke.into_iter().map(|p| (p.x, p.y)).collect())
            .collect()
    }

    #[test]
    fn a_drawing_is_moved_and_resized_with_its_line_as_thick_as_before() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        let strokes = vec![vec![
            Point { x: 100.0, y: 100.0 },
            Point { x: 200.0, y: 150.0 },
        ]];
        doc.add_ink(0, &strokes, InkColor::Blue, InkWidth::Medium)
            .expect("ink");
        let [listed] = &doc.page_annotations(0).expect("annotations")[..] else {
            panic!("one drawing");
        };
        let (id, before) = (listed.id, listed.rect);

        // Moved: the points go with it, exactly.
        let moved = Rect {
            x0: before.x0 + 50.0,
            y0: before.y0 + 30.0,
            x1: before.x1 + 50.0,
            y1: before.y1 + 30.0,
        };
        doc.set_annotation_rect(0, id, moved).expect("move");
        assert!(rect_near(
            annotation(&doc, 0, id.0).expect("listed").rect,
            moved
        ));
        assert_eq!(first_points(&doc), [[(150.0, 130.0), (250.0, 180.0)]]);

        // Resized to twice as wide and three times as high: the points spread over the new
        // rectangle, less the margin around the line, which is as it was.
        let bigger = Rect {
            x0: moved.x0,
            y0: moved.y0,
            x1: moved.x0 + 2.0 * (moved.x1 - moved.x0),
            y1: moved.y0 + 3.0 * (moved.y1 - moved.y0),
        };
        doc.set_annotation_rect(0, id, bigger).expect("resize");
        assert!(rect_near(
            annotation(&doc, 0, id.0).expect("listed").rect,
            bigger
        ));
        let margin = 2.5 + 6.0;
        let strokes = first_points(&doc);
        let [stroke] = &strokes[..] else {
            panic!("one stroke");
        };
        let &[from, to] = &stroke[..] else {
            panic!("two points");
        };
        assert!(near(from.0, bigger.x0 + margin) && near(from.1, bigger.y0 + margin));
        assert!(near(to.0, bigger.x1 - margin) && near(to.1, bigger.y1 - margin));

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let [dict] = &annotation_dicts(&reopened, "Ink")[..] else {
            panic!("one dictionary");
        };
        let width = dict.get_dict("BS").unwrap().expect("border style");
        assert!(near(
            width.get_dict("W").unwrap().unwrap().as_float().unwrap(),
            2.5
        ));
    }

    #[test]
    fn a_stamp_is_moved_and_resized_keeping_its_shape_and_other_annotations_are_not() {
        let mut doc = PdfDocument::from_bytes(&annotated_pdf()).expect("open");
        let wide = Rect {
            x0: 50.0,
            y0: 500.0,
            x1: 240.0,
            y1: 550.0,
        };
        doc.add_stamp(0, wide, StampName::Approved).expect("stamp");
        let id = doc
            .page_annotations(0)
            .expect("annotations")
            .into_iter()
            .find(|annotation| annotation.kind == AnnotationKind::Stamp)
            .expect("the stamp")
            .id;

        // Half the size, as wide as it is high: the same shape.
        let half = Rect {
            x0: 100.0,
            y0: 200.0,
            x1: 195.0,
            y1: 225.0,
        };
        doc.set_annotation_rect(0, id, half).expect("resize");
        assert!(rect_near(
            annotation(&doc, 0, id.0).expect("listed").rect,
            half
        ));

        // A rectangle of another shape: the stamp keeps its own, centered in it.
        let long = Rect {
            x0: 100.0,
            y0: 300.0,
            x1: 400.0,
            y1: 350.0,
        };
        doc.set_annotation_rect(0, id, long).expect("resize");
        let fitted = Rect {
            x0: 250.0 - 95.0,
            y0: 300.0,
            x1: 250.0 + 95.0,
            y1: 350.0,
        };
        assert!(rect_near(
            annotation(&doc, 0, id.0).expect("listed").rect,
            fitted
        ));

        // The square the document had (7) can now be moved (B4-05); what is not movable (note,
        // highlight) and what is not there are not moved.
        doc.set_annotation_rect(0, AnnotationId(7), half)
            .expect("move rectangle");
        for other in [5, 4, 999] {
            assert!(
                matches!(
                    doc.set_annotation_rect(0, AnnotationId(other), half),
                    Err(EngineError::InvalidEdit(_))
                ),
                "annotation {other}"
            );
        }
        assert!(matches!(
            doc.set_annotation_rect(3, id, half),
            Err(EngineError::PageOutOfRange(3))
        ));
    }

    #[test]
    fn rotating_pages_turns_them_on_top_of_their_rotation() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        doc.rotate_pages(&[0], 90).expect("rotate");
        assert_eq!(doc.page_size(0).expect("size"), (792.0, 612.0));
        assert_eq!(doc.page_size(1).expect("size"), (612.0, 792.0));
        // Three more quarter turns bring it back.
        doc.rotate_pages(&[0], 270).expect("rotate");
        assert_eq!(doc.page_size(0).expect("size"), (612.0, 792.0));
    }

    #[test]
    fn a_bad_rotation_changes_nothing() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        assert!(matches!(
            doc.rotate_pages(&[0, 2], 90),
            Err(EngineError::PageOutOfRange(2))
        ));
        assert!(matches!(
            doc.rotate_pages(&[0], 45),
            Err(EngineError::InvalidRotation)
        ));
        assert_eq!(doc.page_size(0).expect("size"), (612.0, 792.0));
    }

    /// The first line of text on each page: which page is where.
    fn page_titles(doc: &PdfDocument) -> Vec<String> {
        (0..doc.page_count().expect("count"))
            .map(|page| {
                doc.page_text(page, 1_000)
                    .expect("text")
                    .lines
                    .first()
                    .map_or_else(String::new, |line| line.text.clone())
            })
            .collect()
    }

    /// The titles of `multi-page-10.pdf`'s pages `numbers` (1-based).
    fn titles(numbers: &[u32]) -> Vec<String> {
        numbers.iter().map(|n| format!("Page {n} of 10")).collect()
    }

    #[test]
    fn deleting_pages_removes_them_and_leaves_one_at_least() {
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        doc.delete_pages(&[9, 0, 4]).expect("delete");
        assert_eq!(page_titles(&doc), titles(&[2, 3, 4, 6, 7, 8, 9]));
        // Out of range, twice, none or all: refused, and nothing changes.
        assert!(matches!(
            doc.delete_pages(&[7]),
            Err(EngineError::PageOutOfRange(7))
        ));
        assert!(matches!(
            doc.delete_pages(&[1, 1]),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.delete_pages(&[]),
            Err(EngineError::InvalidEdit(_))
        ));
        assert!(matches!(
            doc.delete_pages(&(0..7).collect::<Vec<_>>()),
            Err(EngineError::NoPageLeft)
        ));
        assert_eq!(doc.page_count().expect("count"), 7);
        doc.delete_pages(&(1..7).collect::<Vec<_>>())
            .expect("all but one");
        assert_eq!(page_titles(&doc), titles(&[2]));
    }

    #[test]
    fn moved_pages_go_together_before_a_page() {
        let open = || PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        for (pages, before, expected) in [
            // Page 5 to the front (the card's example).
            (vec![4], 0, vec![5, 1, 2, 3, 4, 6, 7, 8, 9, 10]),
            // Two pages, listed out of order, before page 9: together, in document order.
            (vec![5, 1], 8, vec![1, 3, 4, 5, 7, 8, 2, 6, 9, 10]),
            (vec![0, 2], 10, vec![2, 4, 5, 6, 7, 8, 9, 10, 1, 3]),
            (vec![9, 8], 1, vec![1, 9, 10, 2, 3, 4, 5, 6, 7, 8]),
            // Before one of themselves, or all of them: already in place.
            (vec![3, 4], 4, (1..=10).collect()),
            ((0..10).collect(), 10, (1..=10).collect()),
        ] {
            let mut doc = open();
            doc.move_pages(&pages, before).expect("move");
            assert_eq!(
                page_titles(&doc),
                titles(&expected),
                "{pages:?} before {before}"
            );
        }
        let mut doc = open();
        assert!(matches!(
            doc.move_pages(&[0], 11),
            Err(EngineError::PageOutOfRange(11))
        ));
        assert!(matches!(
            doc.move_pages(&[10], 0),
            Err(EngineError::PageOutOfRange(10))
        ));
        assert!(matches!(
            doc.move_pages(&[2, 2], 0),
            Err(EngineError::InvalidEdit(_))
        ));
        assert_eq!(page_titles(&doc), titles(&(1..=10).collect::<Vec<_>>()));
    }

    #[test]
    fn a_blank_page_goes_where_asked_the_size_another_is_shown_at() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        // Page 1 turned a quarter: shown landscape.
        doc.rotate_pages(&[0], 90).expect("rotate");
        doc.insert_blank_page(0, 0).expect("before the first");
        doc.insert_blank_page(3, 2).expect("after the last");
        let sizes: Vec<_> = (0..doc.page_count().expect("count"))
            .map(|page| doc.page_size(page).expect("size"))
            .collect();
        assert_eq!(
            sizes,
            [
                (792.0, 612.0),
                (792.0, 612.0),
                (612.0, 792.0),
                (612.0, 792.0)
            ]
        );
        // Blank and upright: landscape by its own size, not turned.
        assert!(doc.page_text(0, 100).expect("text").lines.is_empty());
        assert_eq!(
            doc.doc
                .load_pdf_page(0)
                .expect("page")
                .rotation()
                .expect("rotation"),
            0
        );
        assert!(matches!(
            doc.insert_blank_page(5, 0),
            Err(EngineError::PageOutOfRange(5))
        ));
        assert!(matches!(
            doc.insert_blank_page(0, 4),
            Err(EngineError::PageOutOfRange(4))
        ));
        assert_eq!(doc.page_count().expect("count"), 4);
    }

    #[test]
    fn a_deleted_page_leaves_the_file_even_where_a_link_pointed_to_it() {
        // Page 1 links to page 3 (a destination) and to page 2 (a GoTo action).
        let mut doc = PdfDocument::from_bytes(&corpus("benign/internal-links.pdf")).expect("open");
        doc.delete_pages(&[2]).expect("delete page 3");
        let (file, _) = saved(&doc);
        assert!(
            !contains(&file, b"(Page 3) Tj"),
            "page 3 is still in the file"
        );
        assert!(contains(&file, b"(Page 2) Tj"));
        // Both links are still there; the one to page 3 goes nowhere.
        let reopened = PdfDocument::from_bytes(&file).expect("reopen");
        let targets: Vec<_> = reopened
            .page_links(0, 10)
            .expect("links")
            .into_iter()
            .map(|link| link.target)
            .collect();
        assert_eq!(targets, [OutlineTarget::None, OutlineTarget::Page(1)]);
    }

    #[test]
    fn a_deleted_page_leaves_the_file_even_where_the_outline_pointed_to_it() {
        let mut doc =
            PdfDocument::from_bytes(&corpus("benign/outline-3-levels.pdf")).expect("open");
        doc.delete_pages(&[2]).expect("delete");
        let (file, _) = saved(&doc);
        assert!(!contains(&file, b"(Subsection 1.1.1) Tj"));
        let outline = PdfDocument::from_bytes(&file)
            .expect("reopen")
            .outline(100, 64)
            .expect("outline");
        let targets: Vec<_> = outline
            .entries
            .iter()
            .map(|entry| (entry.title.as_str(), entry.target.clone()))
            .collect();
        assert_eq!(
            targets,
            [
                ("Chapter 1", OutlineTarget::Page(0)),
                ("Section 1.1", OutlineTarget::Page(1)),
                ("Subsection 1.1.1", OutlineTarget::None),
                ("Chapter 2", OutlineTarget::Page(2)),
                ("Section 2.1", OutlineTarget::Page(3)),
                ("Appendix", OutlineTarget::Page(4)),
            ]
        );
    }

    #[test]
    fn a_deleted_page_leaves_neither_its_form_fields_nor_its_structure_behind() {
        // Each page has a filled field; page two's figure has alt text (tests/corpus).
        let mut doc =
            PdfDocument::from_bytes(&corpus("benign/tagged-form-two-pages.pdf")).expect("open");
        doc.delete_pages(&[1]).expect("delete page two");
        let (file, _) = saved(&doc);
        assert!(!contains(&file, b"Figure alt text that only page two has"));
        assert!(!contains(&file, b"Field value that only page two has"));
        assert!(contains(&file, b"Field value on page one"));

        let reopened = mupdf::pdf::PdfDocument::from_bytes(&file).expect("reopen");
        let catalog = reopened.catalog().expect("catalog");
        let fields = catalog
            .get_dict("AcroForm")
            .expect("form")
            .expect("form")
            .get_dict("Fields")
            .expect("fields")
            .expect("fields");
        assert_eq!(fields.len().expect("fields"), 1);
        // The structure tree keeps page one's paragraph.
        let paragraphs = catalog
            .get_dict("StructTreeRoot")
            .expect("tree")
            .expect("tree")
            .get_dict("K")
            .expect("document")
            .expect("document")
            .get_dict("K")
            .expect("kids")
            .expect("kids");
        assert_eq!(paragraphs.len().expect("kids"), 1);
        let kind = paragraphs
            .get_array(0)
            .expect("kid")
            .expect("kid")
            .get_dict("S")
            .expect("type")
            .expect("type")
            .as_name()
            .expect("name");
        assert_eq!(kind, b"P");
    }

    #[test]
    fn saving_rewrites_the_document_with_its_edits() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        assert!(!doc.is_signed());
        doc.rotate_pages(&[1], 180).expect("rotate");
        let (file, incremental) = saved(&doc);
        assert!(!incremental);
        assert!(file.starts_with(b"%PDF-"));
        let reopened = mupdf::pdf::PdfDocument::from_bytes(&file).expect("reopen");
        let rotation = |page| {
            reopened
                .load_pdf_page(page)
                .expect("page")
                .rotation()
                .expect("rotation")
        };
        assert_eq!((rotation(0), rotation(1)), (0, 180));
    }

    #[test]
    fn a_signed_document_is_appended_to() {
        let original = corpus("benign/signed.pdf");
        let mut doc = PdfDocument::from_bytes(&original).expect("open");
        assert!(doc.is_signed());
        doc.rotate_pages(&[0], 90).expect("rotate");
        let (file, incremental) = saved(&doc);
        assert!(incremental);
        // The signed bytes come first, unchanged: the signature still covers them.
        assert!(file.len() > original.len());
        assert_eq!(&file[..original.len()], &original[..]);

        // MuPDF still has the file without what was appended: a second time is refused, whether
        // or not something changed since.
        for _ in 0..2 {
            let mut out = Vec::new();
            assert!(matches!(
                doc.save(&mut out),
                Err(EngineError::AlreadyWritten)
            ));
            assert!(out.is_empty());
            doc.rotate_pages(&[0], 90).expect("rotate");
        }
        // Opened again from what was written, it is appended to.
        let mut doc = PdfDocument::from_bytes(&file).expect("open again");
        doc.rotate_pages(&[0], 90).expect("rotate");
        let (again, incremental) = saved(&doc);
        assert!(incremental && again.starts_with(&file));
        let page = PdfDocument::from_bytes(&again).expect("open").page_size(0);
        assert_eq!(
            page.expect("size"),
            PdfDocument::from_bytes(&original)
                .and_then(|doc| doc.page_size(0))
                .expect("size")
        );
    }

    #[test]
    fn a_signed_document_that_could_not_be_written_is_not_appended_to_either() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut doc = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).expect("open");
        doc.rotate_pages(&[0], 90).expect("rotate");
        assert!(doc.save(&mut Full).is_err());
        assert!(matches!(
            doc.save(&mut Vec::new()),
            Err(EngineError::AlreadyWritten)
        ));
    }

    #[test]
    fn a_signed_document_repaired_while_a_copy_was_written_is_not_rewritten() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [] /SigFlags 3 >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Extra 4 0 R >>",
            "(read only when the document is written whole)",
        ]);
        // The place of object 4 is wrong: MuPDF notices, and repairs the document.
        let text = String::from_utf8(bytes).expect("text");
        let (head, tail) = text.split_at(text.find("xref").expect("xref"));
        let mut lines: Vec<_> = tail.split_inclusive('\n').map(str::to_owned).collect();
        lines[6] = "0000000030 00000 n \n".to_owned();
        let bytes = format!("{head}{}", lines.concat()).into_bytes();

        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(doc.is_signed() && doc.doc.can_be_saved_incrementally());
        assert!(doc.pages_copy(&[0], &mut Vec::new()).is_ok());
        assert!(!doc.doc.can_be_saved_incrementally(), "it was repaired");
        assert!(matches!(
            doc.save(&mut Vec::new()),
            Err(EngineError::AlreadyWritten)
        ));
    }

    #[test]
    fn a_signed_document_written_as_a_copy_is_not_appended_to_either() {
        let marks = ipc_contract::worker::WorkerPageMarks::from_page_marks(
            ipc_contract::types::PageMarks {
                page_number: Some(ipc_contract::types::PageNumberMark {
                    format: ipc_contract::types::PageNumberFormat::Page,
                    start: 1,
                    position: ipc_contract::types::PageMarkPosition::BottomCenter,
                }),
                bates: None,
                header_footer: None,
                font_size: 12.0,
                color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                margin_pt: 36.0,
                pages: ipc_contract::types::PageMarkPages::All,
            },
            ipc_contract::worker::PageNumberParts {
                page_before: "",
                page_after: "",
                total_before: "",
                total_middle: "/",
                total_after: "",
            },
        );
        let copies: [fn(&PdfDocument, &ipc_contract::worker::WorkerPageMarks, &mut Vec<u8>); 3] = [
            |doc, _, out| assert!(doc.privacy_copy(&[7; 16], out).is_ok()),
            |doc, _, out| assert!(doc.pages_copy(&[0], out).is_ok()),
            |doc, marks, out| assert!(doc.page_marks_copy(marks, out).is_ok()),
        ];
        for copy in copies {
            let mut doc = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).expect("open");
            doc.rotate_pages(&[0], 90).expect("rotate");
            let mut out = Vec::new();
            copy(&doc, &marks, &mut out);
            assert!(!out.is_empty());
            let mut out = Vec::new();
            assert!(matches!(
                doc.save(&mut out),
                Err(EngineError::AlreadyWritten)
            ));
            assert!(out.is_empty());
        }
    }

    #[test]
    fn looking_for_personal_data_below_the_layers_counts_as_writing() {
        let doc = PdfDocument::from_bytes(&corpus("benign/layers-panel.pdf")).expect("open");
        assert!(!doc.stale.get());
        doc.without_layers().expect("copy").expect("has layers");
        assert!(doc.stale.get());
    }

    /// Applying redactions writes the document on the way, to read what is below its layers.
    #[test]
    fn a_write_that_is_a_part_of_an_edit_does_not_count_as_one() {
        use ipc_contract::worker::WorkerEdit;
        let mark = |x0: f32| WorkerEdit::AddRedaction {
            page: 0,
            rect: ipc_contract::types::Rect {
                x0,
                y0: 10.0,
                x1: x0 + 50.0,
                y1: 40.0,
            },
        };
        let mut doc = PdfDocument::from_bytes(&corpus("benign/layers-panel.pdf")).expect("open");
        for edit in [mark(10.0), WorkerEdit::ApplyRedactions, mark(100.0)] {
            crate::serve::apply(&mut doc, &edit).expect("edit");
            assert!(!doc.reopen_first(), "{edit:?}");
        }
        // One made for a copy does, also when redactions are applied after it.
        doc.without_layers().expect("copy").expect("has layers");
        crate::serve::apply(&mut doc, &WorkerEdit::ApplyRedactions).expect("apply");
        assert!(doc.stale.get());
    }

    #[test]
    fn a_document_opened_again_with_other_numbers_does_not_take_over() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] >> >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] >>",
            "<< /FT /Tx /T (one) >>",
            "<< /FT /Tx /T (two) >>",
        ]);
        let open = || PdfDocument::from_bytes(&bytes).expect("open");
        let note = |doc: &mut PdfDocument| {
            doc.add_note(0, Point { x: 50.0, y: 50.0 }, "note")
                .expect("note");
        };
        let bookmark = |doc: &mut PdfDocument| {
            doc.add_bookmark(None, 0, "here", 0).expect("bookmark");
        };
        let field = |doc: &mut PdfDocument| {
            let mut form = doc
                .doc
                .catalog()
                .unwrap()
                .get_dict("AcroForm")
                .unwrap()
                .unwrap();
            let mut fields = form.get_dict("Fields").unwrap().unwrap();
            fields.array_delete(0).unwrap();
            fields
                .array_push(doc.doc.new_indirect(5, 0).unwrap())
                .unwrap();
            form.dict_put("Fields", fields).unwrap();
        };
        // An object more: what is added after it has another number.
        let object = |doc: &mut PdfDocument| {
            let dict = doc.doc.new_dict().unwrap();
            doc.doc.add_object(&dict).unwrap();
        };
        type Change<'a> = &'a dyn Fn(&mut PdfDocument);
        let take = |before: &[Change], again: &[Change]| {
            let (mut one, mut other) = (open(), open());
            before.iter().for_each(|change| change(&mut one));
            again.iter().for_each(|change| change(&mut other));
            other.take_view(&mut one).expect("take")
        };
        assert!(take(&[], &[]));
        assert!(take(&[&object], &[]), "nothing the app knows is different");
        let blank: Change = &|doc| doc.insert_blank_page(1, 0).unwrap();
        for change in [&note as Change, &bookmark, blank] {
            assert!(take(&[change], &[change]));
            assert!(!take(&[&object, change], &[change]));
        }
        assert!(!take(&[&field], &[]));
    }

    #[test]
    fn a_document_opened_again_shows_the_layers_that_were_shown() {
        let bytes = corpus("benign/layers-panel.pdf");
        let original = PdfDocument::from_bytes(&bytes).expect("open");
        let as_opened = original.layers().expect("layers");
        for index in 0..as_opened.entries.len() as u32 {
            let mut before = PdfDocument::from_bytes(&bytes).expect("open");
            let shown = before.toggle_layer(index).expect("toggle");
            let mut again = PdfDocument::from_bytes(&bytes).expect("open again");
            assert!(again.take_view(&mut before).expect("take"));
            assert_eq!(again.layers().expect("layers"), shown);
        }
    }

    #[test]
    fn only_the_same_document_takes_the_place_of_one() {
        let bytes = corpus("benign/multi-page-10.pdf");
        let open = || PdfDocument::from_bytes(&bytes).expect("open");
        let at = Point { x: 100.0, y: 100.0 };
        let mut before = open();
        before.add_note(0, at, "one").expect("note");
        assert!(!open().take_view(&mut before).expect("take"));
        let mut same = open();
        same.add_note(0, at, "one").expect("note");
        assert!(same.take_view(&mut before).expect("take"));
        // As many objects, but the pages are in another order.
        let mut moved = open();
        moved.move_pages(&[0], 3).expect("move");
        assert!(!open().take_view(&mut moved).expect("take"));
    }

    #[test]
    fn the_owner_password_lifts_the_authors_restrictions() {
        let restricted = corpus("benign/restricted-open-password.pdf");
        let with_user = PdfDocument::open(&restricted, Some("user"))
            .expect("open")
            .permissions();
        assert_eq!(
            with_user,
            DocumentPermissions {
                copy: false,
                print: false,
                print_high_quality: false,
                ..DocumentPermissions::ALL
            }
        );
        let with_owner = PdfDocument::open(&restricted, Some("owner")).expect("open");
        assert_eq!(with_owner.permissions(), DocumentPermissions::ALL);
        // Without an open password nothing is typed, so the restrictions stay, as in Acrobat.
        let no_open_password =
            PdfDocument::from_bytes(&corpus("benign/restricted-no-copy-no-print.pdf"))
                .expect("open");
        assert!(!no_open_password.permissions().copy);
    }

    #[test]
    fn an_encrypted_document_stays_encrypted() {
        let mut doc =
            PdfDocument::open(&corpus("benign/encrypted-aes256.pdf"), Some("user")).expect("open");
        doc.rotate_pages(&[0], 90).expect("rotate");
        let (file, _) = saved(&doc);
        assert!(matches!(
            PdfDocument::from_bytes(&file),
            Err(EngineError::Encrypted)
        ));
        let reopened = PdfDocument::open(&file, Some("user")).expect("reopen");
        assert_eq!(
            reopened.page_size(0).expect("size"),
            doc.page_size(0).expect("size")
        );
        assert!(matches!(
            PdfDocument::open(&file, Some("wrong")),
            Err(EngineError::WrongPassword)
        ));
    }

    /// The bytes of the copy `doc` makes with these settings.
    fn encrypted(
        doc: &PdfDocument,
        open: Option<&str>,
        owner: &str,
        restrictions: Restrictions,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        doc.encrypted_copy(open, owner, restrictions, &mut out)
            .expect("encrypted copy");
        out
    }

    fn has(bytes: &[u8], needle: &[u8]) -> bool {
        bytes.windows(needle.len()).any(|window| window == needle)
    }

    #[test]
    fn a_copy_needs_its_open_password_and_is_encrypted_with_aes_256() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        doc.rotate_pages(&[0], 90).unwrap();
        let bytes = encrypted(
            &doc,
            Some("pw-open-7Qz"),
            "pw-owner-7Qz",
            Restrictions::default(),
        );
        // AES-256 (revision 6), and neither password is in the file.
        assert!(has(&bytes, b"/AESV3") && has(&bytes, b"/R 6"), "AES-256");
        assert!(!has(&bytes, b"pw-open-7Qz") && !has(&bytes, b"pw-owner-7Qz"));
        // It does not open without the password, nor with another; either of its own opens it.
        assert!(matches!(
            PdfDocument::from_bytes(&bytes),
            Err(EngineError::Encrypted)
        ));
        assert!(matches!(
            PdfDocument::open(&bytes, Some("pw-other-7Qz")),
            Err(EngineError::WrongPassword)
        ));
        for password in ["pw-open-7Qz", "pw-owner-7Qz"] {
            let opened = PdfDocument::open(&bytes, Some(password)).expect("opens");
            assert_eq!(opened.page_count().unwrap(), 2);
            // The edit is in it, nothing is restricted.
            assert_eq!(opened.page_size(0).unwrap(), doc.page_size(0).unwrap());
            assert_eq!(opened.permissions(), DocumentPermissions::ALL);
        }
        // The document itself is as it was.
        assert!(!doc.is_encrypted());
    }

    #[test]
    fn what_is_restricted_is_obeyed_unless_the_permissions_password_opened_the_copy() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let copy = |print, copy, modify| {
            let restrictions = Restrictions {
                print,
                copy,
                modify,
            };
            // The open password opens it as restricted; the permissions password lifts them.
            let bytes = encrypted(&doc, Some("pw-open-7Qz"), "pw-owner-7Qz", restrictions);
            let restricted = PdfDocument::open(&bytes, Some("pw-open-7Qz"))
                .expect("opens")
                .permissions();
            let lifted = PdfDocument::open(&bytes, Some("pw-owner-7Qz"))
                .expect("opens")
                .permissions();
            // With no open password anyone opens it, restricted: it asks for no password, so the
            // permissions password cannot be given here.
            let bytes = encrypted(&doc, None, "pw-owner-7Qz", restrictions);
            let anyone = PdfDocument::from_bytes(&bytes)
                .expect("opens")
                .permissions();
            assert_eq!(restricted, anyone);
            (restricted, lifted)
        };
        let (printing, owner) = copy(true, false, false);
        assert_eq!(
            (printing.print, printing.print_high_quality, printing.copy),
            (false, false, true)
        );
        assert!(printing.modify && printing.assemble && printing.annotate && printing.fill_forms);
        assert_eq!(owner, DocumentPermissions::ALL);

        let (copying, owner) = copy(false, true, false);
        assert_eq!(
            (copying.copy, copying.print, copying.modify),
            (false, true, true)
        );
        assert_eq!(owner, DocumentPermissions::ALL);

        let (changing, owner) = copy(false, false, true);
        assert_eq!(
            (
                changing.modify,
                changing.assemble,
                changing.annotate,
                changing.fill_forms,
                changing.print,
                changing.copy
            ),
            (false, false, false, false, true, true)
        );
        assert_eq!(owner, DocumentPermissions::ALL);

        let (everything, _) = copy(true, true, true);
        assert!(!everything.print && !everything.copy && !everything.modify);
    }

    #[test]
    fn a_password_a_copy_cannot_have_is_refused_not_a_crash() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let long = "p".repeat(MAX_NEW_PASSWORD_BYTES as usize + 1);
        let longest = "p".repeat(MAX_NEW_PASSWORD_BYTES as usize);
        let ask = |open: Option<&str>, owner: &str| {
            doc.encrypted_copy(open, owner, Restrictions::default(), &mut Vec::new())
        };
        assert!(ask(Some(&longest), &longest).is_ok());
        for (open, owner) in [
            (Some(long.as_str()), "owner"),
            (Some("open"), long.as_str()),
            (Some(""), "owner"),
            (Some("open"), ""),
            (Some("op\0en"), "owner"),
            (None, "own\0er"),
        ] {
            assert!(
                matches!(ask(open, owner), Err(EngineError::InvalidEdit(_))),
                "{open:?} {owner:?}"
            );
        }
    }

    #[test]
    fn an_encrypted_document_has_no_encrypted_copy_and_is_left_as_it_was() {
        let doc =
            PdfDocument::open(&corpus("benign/encrypted-aes256.pdf"), Some("user")).expect("open");
        assert!(matches!(
            doc.encrypted_copy(
                Some("pw-new-7Qz"),
                "pw-owner-7Qz",
                Restrictions::default(),
                &mut Vec::new()
            ),
            Err(EngineError::EncryptedCopy)
        ));
        // It still saves as it was encrypted.
        let (file, _) = saved(&doc);
        assert!(matches!(
            PdfDocument::from_bytes(&file),
            Err(EngineError::Encrypted)
        ));
        assert!(PdfDocument::open(&file, Some("user")).is_ok());
    }

    #[test]
    fn making_a_copy_does_not_change_what_the_document_saves_as() {
        let doc = PdfDocument::from_bytes(&two_page_pdf()).unwrap();
        let before = saved(&doc).0;
        let _ = encrypted(
            &doc,
            Some("pw-open-7Qz"),
            "pw-owner-7Qz",
            Restrictions::default(),
        );
        let after = saved(&doc).0;
        // Not encrypted, and the same pages.
        assert!(PdfDocument::from_bytes(&after).is_ok());
        assert_eq!(before.len(), after.len());
        assert!(!has(&after, b"/Encrypt"));
    }

    #[test]
    fn a_signed_document_has_no_encrypted_copy() {
        let signed = PdfDocument::from_bytes(&corpus("benign/signed.pdf")).expect("open");
        assert!(signed.is_signed());
        let mut out = Vec::new();
        assert!(matches!(
            signed.encrypted_copy(Some("open"), "owner", Restrictions::default(), &mut out),
            Err(EngineError::Signed)
        ));
        assert!(out.is_empty());
    }

    #[test]
    fn a_decrypted_copy_opens_without_password_and_is_left_as_it_was() {
        let bytes = corpus("benign/encrypted-aes256.pdf");
        let doc = PdfDocument::open(&bytes, Some("user")).expect("open");
        assert!(doc.is_encrypted());

        // Wrong password rejected with WrongPassword
        let mut out = Vec::new();
        assert!(matches!(
            doc.decrypted_copy("wrong", &mut out),
            Err(EngineError::WrongPassword)
        ));

        // Both user and owner passwords work for unrestricted document
        for pw in ["user", "owner"] {
            let mut out = Vec::new();
            let written = doc.decrypted_copy(pw, &mut out).expect("decrypted copy");
            assert_eq!(out.len() as u64, written);
            assert!(!has(&out, b"/Encrypt"));

            let copy = PdfDocument::from_bytes(&out).expect("opens without password");
            assert!(!copy.is_encrypted());
            assert_eq!(copy.page_count().unwrap(), doc.page_count().unwrap());
            assert_eq!(copy.permissions(), DocumentPermissions::ALL);

            let doc_text = doc.page_text(0, 1_000).expect("doc text");
            let copy_text = copy.page_text(0, 1_000).expect("copy text");
            assert_eq!(doc_text.lines, copy_text.lines);
        }

        // The open document still saves as encrypted
        let (file, _) = saved(&doc);
        assert!(matches!(
            PdfDocument::from_bytes(&file),
            Err(EngineError::Encrypted)
        ));
        assert!(PdfDocument::open(&file, Some("user")).is_ok());
    }

    #[test]
    fn a_restricted_document_requires_owner_password_to_decrypt() {
        for name in [
            "benign/restricted-open-password.pdf",
            "benign/encrypted-rc4-40.pdf",
        ] {
            let bytes = corpus(name);
            let doc = PdfDocument::open(&bytes, Some("user")).expect("open");
            let mut out = Vec::new();

            // user password is rejected with NotAllowed
            assert!(
                matches!(
                    doc.decrypted_copy("user", &mut out),
                    Err(EngineError::NotAllowed(_))
                ),
                "{name}: user should be NotAllowed"
            );

            // owner password succeeds and copy has no restrictions
            let mut out = Vec::new();
            doc.decrypted_copy("owner", &mut out)
                .expect("owner decrypts");
            let copy = PdfDocument::from_bytes(&out).expect("opens");
            assert!(!copy.is_encrypted());
            assert_eq!(copy.permissions(), DocumentPermissions::ALL);
        }

        // benign/restricted-no-copy-no-print.pdf: open without password, restricted
        let bytes = corpus("benign/restricted-no-copy-no-print.pdf");
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        let mut out = Vec::new();
        // user password is not the owner password and not the user password (""), so rejected
        assert!(doc.decrypted_copy("user", &mut out).is_err());
        // owner password succeeds
        let mut out = Vec::new();
        doc.decrypted_copy("owner", &mut out)
            .expect("owner decrypts");
        let copy = PdfDocument::from_bytes(&out).expect("opens");
        assert!(!copy.is_encrypted());
        assert_eq!(copy.permissions(), DocumentPermissions::ALL);
    }

    #[test]
    fn unencrypted_documents_and_invalid_passwords_are_refused_for_decrypted_copy() {
        let doc = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
        let mut out = Vec::new();
        assert!(matches!(
            doc.decrypted_copy("password", &mut out),
            Err(EngineError::InvalidEdit(_))
        ));

        // On an encrypted document, bad passwords are rejected
        let enc =
            PdfDocument::open(&corpus("benign/encrypted-aes256.pdf"), Some("user")).expect("open");
        for bad in ["", &"p".repeat(MAX_PASSWORD_BYTES as usize + 1), "a\0b"] {
            assert!(
                matches!(
                    enc.decrypted_copy(bad, &mut out),
                    Err(EngineError::InvalidEdit(_))
                ),
                "bad password: {bad}"
            );
        }
    }

    #[test]
    fn nothing_is_written_beyond_the_limit() {
        let mut out = Vec::new();
        let mut limited = Limited {
            out: &mut out,
            left: 4,
        };
        assert_eq!(limited.write(b"%PDF").expect("fits"), 4);
        let error = limited.write(b"-").expect_err("beyond the limit");
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert_eq!(out, b"%PDF");
    }

    #[test]
    fn a_full_disk_is_told_apart() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        match doc.save(&mut Full) {
            Err(EngineError::Write(error)) => assert_eq!(error.kind(), io::ErrorKind::StorageFull),
            other => panic!("{other:?}"),
        }
    }

    /// The plain copy `prepare_source` makes of the corpus file `name`.
    fn source_of(name: &str, password: Option<&str>) -> PreparedSource {
        PdfDocument::prepare_source(&corpus(name), password).expect("source")
    }

    /// `bytes` without the data of its streams: what a page shows (its text, say) is not what
    /// the file says.
    fn without_streams(bytes: &[u8]) -> Vec<u8> {
        let (mut kept, mut at) = (Vec::new(), 0);
        while let Some(start) = find(&bytes[at..], b"stream") {
            let from = at + start;
            // "endstream" ends a stream; "stream" alone starts one.
            if bytes[..from].ends_with(b"end") {
                kept.extend_from_slice(&bytes[at..from + 6]);
                at = from + 6;
                continue;
            }
            kept.extend_from_slice(&bytes[at..from + 6]);
            match find(&bytes[from..], b"endstream") {
                Some(end) => at = from + end,
                None => return kept,
            }
        }
        kept.extend_from_slice(&bytes[at..]);
        kept
    }

    fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    /// Whether `name` (without its slash) is a name in the PDF `bytes`, outside its streams:
    /// followed by a delimiter, so that `/AA` is not `/AAPL`.
    fn has_name(bytes: &[u8], name: &str) -> bool {
        let token = format!("/{name}");
        let bytes = without_streams(bytes);
        bytes.windows(token.len() + 1).any(|window| {
            window.starts_with(token.as_bytes())
                && matches!(
                    window[token.len()],
                    b' ' | b'\r' | b'\n' | b'\t' | b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')'
                )
        })
    }

    #[test]
    fn the_pages_of_another_file_go_in_at_a_place_in_their_order() {
        let source = source_of("benign/mixed-page-sizes.pdf", None);
        assert_eq!(source.pages, 4);
        let sizes = |doc: &PdfDocument| -> Vec<(u32, u32)> {
            (0..doc.page_count().unwrap())
                .map(|page| {
                    let (width, height) = doc.page_size(page).unwrap();
                    (width.round() as u32, height.round() as u32)
                })
                .collect()
        };
        let own = |doc: &PdfDocument| sizes(doc)[0];
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        let letter = own(&doc);
        let inserted = sizes(&PdfDocument::from_bytes(&source.bytes).expect("copy"));
        assert_eq!(inserted.len(), 4);

        // After the third page.
        doc.insert_pages(3, &source.bytes, &[]).expect("insert");
        assert_eq!(doc.page_count().unwrap(), 14);
        let now = sizes(&doc);
        assert_eq!(&now[..3], &[letter; 3]);
        assert_eq!(&now[3..7], &inserted[..]);
        assert_eq!(&now[7..], &[letter; 7]);
        // The pages around are the ones they were, in their order.
        let titles_now = page_titles(&doc);
        assert_eq!(titles_now[..3], titles(&[1, 2, 3])[..]);
        assert_eq!(titles_now[7..], titles(&[4, 5, 6, 7, 8, 9, 10])[..]);

        // At the start and at the end (the page count).
        doc.insert_pages(0, &source.bytes, &[]).expect("start");
        assert_eq!(sizes(&doc)[..4], inserted[..]);
        let count = doc.page_count().unwrap();
        doc.insert_pages(count, &source.bytes, &[]).expect("end");
        assert_eq!(doc.page_count().unwrap(), count + 4);
        assert_eq!(sizes(&doc)[count as usize..], inserted[..]);
        // Beyond the end there is no place.
        let count = doc.page_count().unwrap();
        assert!(matches!(
            doc.insert_pages(count + 1, &source.bytes, &[]),
            Err(EngineError::PageOutOfRange(_))
        ));
        assert_eq!(doc.page_count().unwrap(), count);
    }

    #[test]
    fn inserted_pages_are_in_the_saved_file_and_show_what_they_showed() {
        let source = source_of("benign/single-page.pdf", None);
        let own_text = PdfDocument::from_bytes(&corpus("benign/single-page.pdf"))
            .expect("open")
            .page_text(0, 1_000)
            .expect("text")
            .lines
            .first()
            .map(|line| line.text.clone())
            .expect("a line");
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        doc.insert_pages(2, &source.bytes, &[]).expect("insert");
        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        assert_eq!(reopened.page_count().unwrap(), 11);
        let titles_now = page_titles(&reopened);
        assert_eq!(titles_now[3], titles(&[3])[0]);
        assert_eq!(titles_now[2], own_text);
        // The page is drawn as it was.
        let drawn = |doc: &PdfDocument, page: u32| doc.render(page, 1.0, 0).expect("render").rgba;
        let original = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).expect("open");
        assert_eq!(drawn(&reopened, 2), drawn(&original, 0));
    }

    #[test]
    fn an_encrypted_file_gives_a_plain_copy_for_its_password_and_none_without() {
        for name in ["benign/encrypted-aes256.pdf", "benign/encrypted-rc4-40.pdf"] {
            let bytes = corpus(name);
            assert!(matches!(
                PdfDocument::prepare_source(&bytes, None),
                Err(EngineError::Encrypted)
            ));
            assert!(matches!(
                PdfDocument::prepare_source(&bytes, Some("not it")),
                Err(EngineError::WrongPassword)
            ));
        }
        let aes = source_of("benign/encrypted-aes256.pdf", Some("user"));
        // Opens with no password at all, and says what the encrypted file did.
        let plain = PdfDocument::from_bytes(&aes.bytes).expect("plain");
        assert!(!plain.is_encrypted());
        assert_eq!(aes.pages, plain.page_count().unwrap());
        let text: Vec<String> = plain
            .page_text(0, 1_000)
            .expect("text")
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect();
        assert!(!text.is_empty());
        // And its pages go into a document.
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        doc.insert_pages(1, &aes.bytes, &[]).expect("insert");
        assert_eq!(doc.page_count().unwrap(), 10 + aes.pages);
        assert!(!has_name(&saved(&doc).0, "Encrypt"));
    }

    #[test]
    fn the_author_who_forbids_copying_forbids_taking_pages_out_unless_the_owner_asks() {
        // Nothing to type, and what the author forbids is forbidden.
        let bytes = corpus("benign/restricted-no-copy-no-print.pdf");
        assert!(matches!(
            PdfDocument::prepare_source(&bytes, None),
            Err(EngineError::NotAllowed(_))
        ));
        // With a password: the user's is held to it, and as in Acrobat the owner's lifts every
        // restriction.
        let bytes = corpus("benign/restricted-open-password.pdf");
        assert!(matches!(
            PdfDocument::prepare_source(&bytes, Some("user")),
            Err(EngineError::NotAllowed(_))
        ));
        assert!(PdfDocument::prepare_source(&bytes, Some("owner")).is_ok());
    }

    #[test]
    fn what_is_active_in_a_source_does_not_come_along_and_is_reported() {
        let active = [
            "malicious/openaction-js.pdf",
            "malicious/js-document-level.pdf",
            "malicious/page-aa.pdf",
            "malicious/field-aa.pdf",
            "malicious/launch.pdf",
            "malicious/submitform.pdf",
            "malicious/importdata.pdf",
            "malicious/gotor-unc.pdf",
            "malicious/gotoe.pdf",
            "malicious/xfa.pdf",
            "malicious/embedded-file.pdf",
            "malicious/remote-filespec.pdf",
            "malicious/openaction-uri.pdf",
        ];
        for name in active {
            let source = source_of(name, None);
            // The scan sees it, so that the banner can say so ...
            assert!(!source.security.findings.is_empty(), "{name}");
            // ... and none of it is in a document that took the pages.
            let mut doc =
                PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
            let before = doc.active_content(ScanBudget::default());
            assert!(before.findings.is_empty());
            doc.insert_pages(5, &source.bytes, &[]).expect("insert");
            let (bytes, _) = saved(&doc);
            for forbidden in [
                "JavaScript",
                "JS",
                "OpenAction",
                "AA",
                "Launch",
                "SubmitForm",
                "ImportData",
                "GoToR",
                "GoToE",
                "XFA",
                "EmbeddedFile",
                "EmbeddedFiles",
                "AcroForm",
                "URI",
                "FS",
            ] {
                assert!(!has_name(&bytes, forbidden), "{name}: /{forbidden}");
            }
            let after = PdfDocument::from_bytes(&bytes).expect("reopen");
            assert!(
                after
                    .active_content(ScanBudget::default())
                    .findings
                    .is_empty(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_source_that_is_no_pdf_or_a_place_that_is_not_there_changes_nothing() {
        let mut doc = PdfDocument::from_bytes(&corpus("benign/multi-page-10.pdf")).expect("open");
        assert!(matches!(
            PdfDocument::prepare_source(b"not a pdf at all", None),
            Err(EngineError::NotPdf)
        ));
        assert!(matches!(
            doc.insert_pages(1, b"not a pdf at all", &[]),
            Err(EngineError::NotPdf)
        ));
        let truncated = &corpus("benign/multi-page-10.pdf")[..200];
        assert!(doc.insert_pages(1, truncated, &[]).is_err());
        assert_eq!(doc.page_count().unwrap(), 10);
        assert_eq!(page_titles(&doc), titles(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
    }

    #[test]
    fn has_layers_reads_oc_properties_and_treats_read_errors_as_true() {
        let no_props = PdfDocument::from_bytes(&corpus("benign/single-page.pdf")).unwrap();
        assert!(!no_props.has_layers());

        let empty_ocgs = PdfDocument::from_bytes(&corpus("benign/layers-empty-ocgs.pdf")).unwrap();
        assert!(!empty_ocgs.has_layers());

        for name in [
            "benign/layers-hidden.pdf",
            "benign/layers-visible.pdf",
            "benign/layers-base-off.pdf",
            "benign/layers-intent-design.pdf",
            "benign/layers-ocmd-ve.pdf",
        ] {
            let doc = PdfDocument::from_bytes(&corpus(name)).unwrap();
            assert!(doc.has_layers(), "{name}");
        }

        // Non-dict /OCProperties and unresolved/broken indirect /OCGs must report true (fail-safe).
        let malformed_props = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /OCProperties 42 >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>",
        ]);
        assert!(
            PdfDocument::from_bytes(&malformed_props)
                .unwrap()
                .has_layers()
        );
    }

    #[test]
    fn fuzz_helpers_provide_valid_font_model_and_stamp() {
        let font = bundled_font();
        assert!(!font.is_empty());
        assert_eq!(&font[..4], &[0, 1, 0, 0]);

        let model = sample_text_box_model("Fuzz Test").expect("text box model");
        assert_eq!(model.text, "Fuzz Test");
        assert!(!model.subset.is_empty());

        let png = sample_stamp_png();
        assert!(!png.is_empty());
        assert!(png.starts_with(&ipc_contract::validate::PNG_SIGNATURE));
    }

    #[test]
    fn shapes_can_be_added_moved_restyled_and_deleted() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");

        // 1. Add Rectangle
        let rect_shape = Shape::Rectangle {
            rect: Rect {
                x0: 50.0,
                y0: 60.0,
                x1: 150.0,
                y1: 160.0,
            },
            cloudy: false,
        };
        doc.add_shape(0, &rect_shape, InkColor::Red, InkWidth::Thin)
            .expect("add rectangle");

        // 2. Add Ellipse
        let ellipse_shape = Shape::Ellipse {
            rect: Rect {
                x0: 200.0,
                y0: 60.0,
                x1: 300.0,
                y1: 160.0,
            },
        };
        doc.add_shape(0, &ellipse_shape, InkColor::Blue, InkWidth::Medium)
            .expect("add ellipse");

        // 3. Add Line
        let line_shape = Shape::Line {
            from: Point { x: 50.0, y: 200.0 },
            to: Point { x: 150.0, y: 250.0 },
            arrow: false,
        };
        doc.add_shape(0, &line_shape, InkColor::Green, InkWidth::Thick)
            .expect("add line");

        // 4. Add Arrow
        let arrow_shape = Shape::Line {
            from: Point { x: 200.0, y: 200.0 },
            to: Point { x: 300.0, y: 250.0 },
            arrow: true,
        };
        doc.add_shape(0, &arrow_shape, InkColor::Black, InkWidth::Medium)
            .expect("add arrow");

        let annots = doc.page_annotations(0).expect("annotations");
        assert_eq!(annots.len(), 4);

        let rect_annot = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Rectangle)
            .expect("rectangle");
        assert_eq!(rect_annot.shape_color, Some(InkColor::Red));
        assert_eq!(rect_annot.shape_width, Some(InkWidth::Thin));

        let ellipse_annot = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Ellipse)
            .expect("ellipse");
        assert_eq!(ellipse_annot.shape_color, Some(InkColor::Blue));
        assert_eq!(ellipse_annot.shape_width, Some(InkWidth::Medium));

        let line_annot = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Line)
            .expect("line");
        assert_eq!(line_annot.shape_color, Some(InkColor::Green));
        assert_eq!(line_annot.shape_width, Some(InkWidth::Thick));
        assert!(line_annot.line_ends.is_some());

        let arrow_annot = annots
            .iter()
            .find(|a| a.kind == AnnotationKind::Arrow)
            .expect("arrow");
        assert_eq!(arrow_annot.shape_color, Some(InkColor::Black));
        assert_eq!(arrow_annot.shape_width, Some(InkWidth::Medium));
        assert!(arrow_annot.line_ends.is_some());

        // Move rectangle
        let moved_rect = Rect {
            x0: 70.0,
            y0: 80.0,
            x1: 170.0,
            y1: 180.0,
        };
        doc.set_annotation_rect(0, rect_annot.id, moved_rect)
            .expect("move rectangle");

        // Change line endpoints
        let new_ends = LineEnds {
            from: Point { x: 60.0, y: 210.0 },
            to: Point { x: 160.0, y: 260.0 },
        };
        doc.set_line_ends(0, line_annot.id, new_ends)
            .expect("set line ends");

        // Change arrow style
        doc.set_shape_style(0, arrow_annot.id, InkColor::Red, InkWidth::Thick)
            .expect("set arrow style");

        let updated_annots = doc.page_annotations(0).expect("annotations");
        let updated_arrow = updated_annots
            .iter()
            .find(|a| a.id == arrow_annot.id)
            .expect("arrow");
        assert_eq!(updated_arrow.shape_color, Some(InkColor::Red));
        assert_eq!(updated_arrow.shape_width, Some(InkWidth::Thick));

        // Delete rectangle
        doc.delete_annotation(0, rect_annot.id).expect("delete");
        let remaining = doc.page_annotations(0).expect("annotations");
        assert_eq!(remaining.len(), 3);
        assert!(!remaining.iter().any(|a| a.id == rect_annot.id));
    }

    #[test]
    fn polygon_polyline_and_cloudy_shapes_have_ap_and_no_privacy_keys() {
        let mut doc = PdfDocument::from_bytes(&two_page_pdf()).expect("open");
        doc.add_shape(
            0,
            &Shape::Rectangle {
                rect: Rect {
                    x0: 40.0,
                    y0: 40.0,
                    x1: 120.0,
                    y1: 100.0,
                },
                cloudy: true,
            },
            InkColor::Red,
            InkWidth::Thin,
        )
        .expect("cloudy rect");
        doc.add_shape(
            0,
            &Shape::Polygon {
                vertices: vec![
                    Point { x: 150.0, y: 50.0 },
                    Point { x: 250.0, y: 50.0 },
                    Point { x: 200.0, y: 130.0 },
                ],
                cloudy: true,
            },
            InkColor::Blue,
            InkWidth::Medium,
        )
        .expect("cloudy polygon");
        doc.add_shape(
            0,
            &Shape::PolyLine {
                vertices: vec![
                    Point { x: 60.0, y: 160.0 },
                    Point { x: 180.0, y: 160.0 },
                    Point { x: 220.0, y: 220.0 },
                ],
            },
            InkColor::Green,
            InkWidth::Thick,
        )
        .expect("polyline");

        let (bytes, _) = saved(&doc);
        let reopened = PdfDocument::from_bytes(&bytes).expect("reopen");
        let annots = annotation_dicts(&reopened, "Square")
            .into_iter()
            .chain(annotation_dicts(&reopened, "Polygon"))
            .chain(annotation_dicts(&reopened, "PolyLine"))
            .collect::<Vec<_>>();
        assert_eq!(annots.len(), 3);
        for dict in annots {
            assert!(dict.get_dict("AP").unwrap().is_some(), "missing /AP");
            for key in ["T", "M", "CreationDate", "NM"] {
                assert!(
                    dict.get_dict(key).unwrap().is_none(),
                    "unexpected /{key} in shape annotation"
                );
            }
        }
    }

    #[test]
    fn shapes_with_unsupported_features_remain_other_and_reject_edits() {
        // Build a PDF with a Square having /BE << /S /C >> (cloud) and /IC [1 0 0] (interior color)
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R] >>",
            "<< /Type /Annot /Subtype /Square /Rect [100 100 200 200] /C [1 0 0] /IC [0 1 0] >>",
            "<< /Type /Annot /Subtype /Square /Rect [100 300 200 400] /C [1 0 0] /BE << /S /C >> >>",
            "<< /Type /Annot /Subtype /Line /Rect [100 500 200 600] /L [100 500 200 600] /Measure << /Type /Measure >> >>",
        ]);
        let mut doc = PdfDocument::from_bytes(&bytes).expect("open");
        let annots = doc.page_annotations(0).expect("annotations");
        assert_eq!(annots.len(), 3);
        for a in &annots {
            assert_eq!(a.kind, AnnotationKind::Other, "must be Other: {:?}", a.id);
        }

        // Moving them via set_annotation_rect fails
        let id = annots[0].id;
        assert!(
            doc.set_annotation_rect(
                0,
                id,
                Rect {
                    x0: 120.0,
                    y0: 120.0,
                    x1: 220.0,
                    y1: 220.0,
                }
            )
            .is_err()
        );

        // Deleting unsupported shapes is allowed
        doc.delete_annotation(0, id).expect("delete unsupported");
        let remaining = doc.page_annotations(0).expect("annotations");
        assert_eq!(remaining.len(), 2);
    }

    #[test]
    fn line_annotation_with_extreme_endpoints_is_omitted_while_others_remain() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R] >>",
            "<< /Type /Annot /Subtype /Line /Rect [10 10 100 100] /L [0 0 2000000 2000000] >>",
            "<< /Type /Annot /Subtype /Text /Rect [20 20 40 40] /Contents (still here) >>",
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        let annots = doc.page_annotations(0).expect("annotations");
        assert_eq!(annots.len(), 1);
        assert_eq!(annots[0].kind, AnnotationKind::Note);
        assert_eq!(annots[0].text.as_deref(), Some("still here"));
    }

    #[test]
    fn ten_thousand_page_normal_document_passes_page_tree_check() {
        let pages = 10_000;
        let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            format!(
                "<< /Type /Pages /Kids [{}] /Count {pages} >>",
                kids.join(" ")
            ),
        ];
        objects.extend(
            (0..pages)
                .map(|_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned()),
        );
        let refs: Vec<&str> = objects.iter().map(String::as_str).collect();
        let bytes = build_pdf(&refs);
        let doc = PdfDocument::from_bytes(&bytes).expect("open 10k page pdf");
        assert_eq!(doc.page_count().expect("page count"), 10_000);
        assert!(doc.check_page_tree_parents().is_ok());
    }

    #[test]
    fn page_labels_normal_document_passes_check() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /St 1 >>] >> >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(doc.check_page_labels().is_ok());
    }

    #[test]
    fn page_labels_absent_passes_check() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(doc.check_page_labels().is_ok());
    }

    #[test]
    fn page_labels_cycle_is_refused() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Kids [4 0 R] >>",
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            doc.check_page_labels(),
            Err(EngineError::CorruptedPageLabels)
        ));
    }

    #[test]
    fn page_labels_shared_child_node_is_refused() {
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Kids [5 0 R 5 0 R] >>",
            "<< /Nums [0 << /S /D >>] >>",
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            doc.check_page_labels(),
            Err(EngineError::CorruptedPageLabels)
        ));
    }

    #[test]
    fn page_labels_deep_tree_is_refused() {
        let depth = 70;
        let mut objects = vec![
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_owned(),
        ];
        for i in 0..depth {
            let next_obj = 5 + i;
            objects.push(format!("<< /Kids [{next_obj} 0 R] >>"));
        }
        objects.push("<< /Nums [0 << /S /D >>] >>".to_owned());
        let refs: Vec<&str> = objects.iter().map(String::as_str).collect();
        let bytes = build_pdf(&refs);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            doc.check_page_labels(),
            Err(EngineError::CorruptedPageLabels)
        ));
    }

    #[test]
    fn page_labels_huge_nums_array_is_refused() {
        let huge_nums = format!("<< /Nums [{}] >>", "0 ".repeat(MAX_PAGE_LABELS_ITEMS + 2));
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            &huge_nums,
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            doc.check_page_labels(),
            Err(EngineError::CorruptedPageLabels)
        ));
    }

    #[test]
    fn page_labels_huge_kids_array_is_refused() {
        let huge_kids = format!("<< /Kids [{}] >>", "0 ".repeat(MAX_PAGE_LABELS_ITEMS + 2));
        let bytes = build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /PageLabels 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            &huge_kids,
        ]);
        let doc = PdfDocument::from_bytes(&bytes).expect("open");
        assert!(matches!(
            doc.check_page_labels(),
            Err(EngineError::CorruptedPageLabels)
        ));
    }
}
