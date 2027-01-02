//! The files whose pages an open document took in, or may be about to (B2-06,
//! docs/architecture/merge.md). The worker makes a clean copy of a file the user chose; the main
//! process keeps that copy here, named by a number, for as long as an edit of the document uses
//! it: the edit names the file, and every time the edit is made again (undo opens the document
//! again and makes all but the last edit again, ADR 0013) the worker is sent the copy with it.
//!
//! So are the files attached to the document (B14-01, docs/architecture/attachments.md), as they
//! are: nobody has looked at their bytes. They have a kind of number of their own, so an edit that
//! takes pages can never be given one; the room they take is the same.
//!
//! The crash recovery journal cannot keep a copy (it is up to 64 MiB; the journal is 4 MiB), so
//! the journal stops before the first edit that uses one (`recovery.rs`).

use std::sync::Arc;

use ipc_contract::limits::{MAX_REMOTE_ADDRESSES, MAX_SOURCES_BYTES};
use ipc_contract::types::{AttachmentFileId, Edit, SecurityFinding, SecurityReport, SourceId};
use ipc_contract::worker::InsertedTextBox;

/// Most files one document keeps copies of.
pub const MAX_SOURCES: usize = 16;

/// There is no room for another copy: every one kept is used by an edit.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

/// What the worker made of a file.
#[derive(Debug)]
pub struct Source {
    /// The clean copy: a plain PDF.
    pub bytes: Vec<u8>,
    pub pages: u32,
    /// The active content the file had, which did not come along (MVP-11).
    pub security: SecurityReport,
    /// The prepared text boxes for the inserted pages.
    pub text_boxes: Vec<InsertedTextBox>,
}

/// A file to attach.
#[derive(Debug)]
pub struct AttachedFile {
    /// As [`clean_attachment_name`](ipc_contract::attachments::clean_attachment_name) leaves it.
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A file a document keeps, by what it is for.
#[derive(Debug, Clone)]
enum Kept {
    Pages(Arc<Source>),
    Attachment(Arc<AttachedFile>),
}

impl Kept {
    fn size(&self) -> usize {
        match self {
            Kept::Pages(source) => {
                source.bytes.len()
                    + source
                        .text_boxes
                        .iter()
                        .map(|text_box| text_box.model.subset.len())
                        .sum::<usize>()
            }
            Kept::Attachment(file) => file.bytes.len(),
        }
    }
}

/// The files a document keeps.
#[derive(Debug, Default)]
pub struct Sources {
    kept: Vec<(u32, Kept)>,
    /// The number the next file gets, whatever it is for: never one that was used, so that a
    /// number never means two files (an edit of the history may still name an old one).
    next: u32,
}

/// The file an edit takes pages from, if it does.
fn pages_from(edit: &Edit) -> Option<SourceId> {
    match edit {
        Edit::InsertPages { source, .. } | Edit::ReplacePages { source, .. } => Some(*source),
        _ => None,
    }
}

/// The number of the file an edit is made with, if it is made with one.
fn used_by(edit: &Edit) -> Option<u32> {
    match edit {
        Edit::AddAttachment { file } => Some(file.0),
        edit => pages_from(edit).map(|source| source.0),
    }
}

impl Sources {
    pub fn pages(&self, id: SourceId) -> Option<u32> {
        self.get(id).map(|source| source.pages)
    }

    /// The copy of file `id` and its prepared text box models, for the worker.
    pub fn bytes_and_text_boxes(&self, id: SourceId) -> Option<(Vec<u8>, Vec<InsertedTextBox>)> {
        self.get(id)
            .map(|source| (source.bytes.clone(), source.text_boxes.clone()))
    }

    pub(crate) fn get(&self, id: SourceId) -> Option<&Arc<Source>> {
        match self.find(id.0)? {
            Kept::Pages(source) => Some(source),
            Kept::Attachment(_) => None,
        }
    }

    /// The name and the bytes of the file to attach `id`, for the worker.
    pub fn attachment(&self, id: AttachmentFileId) -> Option<(String, Vec<u8>)> {
        match self.find(id.0)? {
            Kept::Attachment(file) => Some((file.name.clone(), file.bytes.clone())),
            Kept::Pages(_) => None,
        }
    }

    fn find(&self, id: u32) -> Option<&Kept> {
        self.kept
            .iter()
            .find(|(kept, _)| *kept == id)
            .map(|(_, file)| file)
    }

    /// Keeps `source` as a new file. First the files that no edit of `history` (those done and
    /// those undone, which can be done again) uses are let go: a file that was chosen but not
    /// used is replaced by the user's next choice. If what is left, with this, is more than a
    /// document keeps, there is no room.
    pub fn add<'a>(
        &mut self,
        source: Source,
        history: impl IntoIterator<Item = &'a Edit>,
    ) -> Result<SourceId, Full> {
        self.keep(Kept::Pages(Arc::new(source)), history)
            .map(SourceId)
    }

    /// As [`Sources::add`], for a file to attach.
    pub fn add_attachment<'a>(
        &mut self,
        file: AttachedFile,
        history: impl IntoIterator<Item = &'a Edit>,
    ) -> Result<AttachmentFileId, Full> {
        self.keep(Kept::Attachment(Arc::new(file)), history)
            .map(AttachmentFileId)
    }

    fn keep<'a>(
        &mut self,
        file: Kept,
        history: impl IntoIterator<Item = &'a Edit>,
    ) -> Result<u32, Full> {
        let used: Vec<u32> = history.into_iter().filter_map(used_by).collect();
        self.kept.retain(|(id, _)| used.contains(id));
        let bytes: usize = self.kept.iter().map(|(_, kept)| kept.size()).sum();
        if self.kept.len() >= MAX_SOURCES || bytes + file.size() > MAX_SOURCES_BYTES {
            return Err(Full);
        }
        let id = self.next;
        self.next += 1;
        self.kept.push((id, file));
        Ok(id)
    }

    /// Lets every copy go: the document was written, and the file has the pages.
    pub fn clear(&mut self) {
        self.kept.clear();
    }

    #[cfg(test)]
    pub fn total_bytes(&self) -> usize {
        self.kept.iter().map(|(_, kept)| kept.size()).sum()
    }

    /// What the files that `applied` (the edits the document has) took pages from had that is
    /// active, added to `base` (what the document's own file has): what the banner says. Their
    /// web addresses come after the document's own, in the order of the edits, so an address
    /// keeps its place while edits are made and undone (it is named by its place, B3-08).
    pub fn security(&self, base: &SecurityReport, applied: &[Edit]) -> SecurityReport {
        let mut report = base.clone();
        let mut seen: Vec<SourceId> = Vec::new();
        for id in applied.iter().filter_map(pages_from) {
            if seen.contains(&id) {
                continue;
            }
            seen.push(id);
            let Some(source) = self.get(id) else {
                continue;
            };
            report.scan_complete &= source.security.scan_complete;
            for finding in &source.security.findings {
                add_finding(&mut report.findings, finding);
            }
            for address in &source.security.remote_addresses {
                if report.remote_addresses.len() < MAX_REMOTE_ADDRESSES as usize
                    && !report.remote_addresses.contains(address)
                {
                    report.remote_addresses.push(address.clone());
                }
            }
        }
        report
    }
}

/// Adds `finding` to `findings`: each kind appears once, with the sum of its counts.
fn add_finding(findings: &mut Vec<SecurityFinding>, finding: &SecurityFinding) {
    match findings.iter_mut().find(|known| known.kind == finding.kind) {
        Some(known) => known.count = known.count.saturating_add(finding.count),
        None => findings.push(*finding),
    }
}

#[cfg(test)]
mod tests {
    use ipc_contract::types::FindingKind;

    use super::*;

    fn file(len: usize, pages: u32, findings: &[(FindingKind, u32)]) -> Source {
        Source {
            bytes: vec![0; len],
            pages,
            security: SecurityReport {
                findings: findings
                    .iter()
                    .map(|&(kind, count)| SecurityFinding { kind, count })
                    .collect(),
                scan_complete: true,
                remote_addresses: Vec::new(),
            },
            text_boxes: Vec::new(),
        }
    }

    fn taking(source: SourceId) -> Edit {
        Edit::InsertPages { at: 0, source }
    }

    fn replacing(source: SourceId) -> Edit {
        Edit::ReplacePages {
            first: 0,
            count: 1,
            source,
            from: 0,
            to: 0,
        }
    }

    #[test]
    fn a_file_is_kept_while_an_edit_uses_it_and_its_number_is_not_given_again() {
        let mut sources = Sources::default();
        let a = sources.add(file(10, 3, &[]), []).unwrap();
        assert_eq!(sources.pages(a), Some(3));
        let history = [replacing(a)];
        let b = sources.add(file(10, 5, &[]), &history).unwrap();
        assert_eq!((sources.pages(a), sources.pages(b)), (Some(3), Some(5)));
        // The edit is gone from the history (saved, or undone and replaced): so are the files.
        let c = sources.add(file(10, 1, &[]), []).unwrap();
        assert_eq!((sources.pages(a), sources.pages(b)), (None, None));
        assert!(c.0 > b.0);
        assert_eq!(
            sources.bytes_and_text_boxes(c),
            Some((vec![0; 10], Vec::new()))
        );
        sources.clear();
        assert_eq!(sources.pages(c), None);
    }

    #[test]
    fn a_document_keeps_so_many_files_and_so_many_bytes() {
        let mut sources = Sources::default();
        let mut history = Vec::new();
        for _ in 0..MAX_SOURCES {
            let id = sources.add(file(1, 1, &[]), &history).unwrap();
            history.push(taking(id));
        }
        assert_eq!(sources.add(file(1, 1, &[]), &history), Err(Full));
        history.remove(0);
        assert!(sources.add(file(1, 1, &[]), &history).is_ok());

        // And bytes: two of the most one may be, in one document, do not fit with a third.
        let mut sources = Sources::default();
        let big = ipc_contract::limits::MAX_SOURCE_BYTES;
        let a = sources.add(file(big, 1, &[]), []).unwrap();
        let history = [taking(a)];
        let b = sources.add(file(big, 1, &[]), &history).unwrap();
        let history = [taking(a), taking(b)];
        assert_eq!(sources.add(file(1, 1, &[]), &history), Err(Full));

        // Text box models count towards MAX_SOURCES_BYTES.
        let mut sources = Sources::default();
        let mut with_tb = file(big - 100, 1, &[]);
        with_tb.text_boxes.push(InsertedTextBox {
            page: 0,
            rect: ipc_contract::types::Rect {
                x0: 0.0,
                y0: 0.0,
                x1: 100.0,
                y1: 100.0,
            },
            model: ipc_contract::worker::TextBoxModel {
                text: "hi".to_owned(),
                font: "Arial".to_owned(),
                face: 0,
                view_only: false,
                base: "ABCDEF+Arial".to_owned(),
                ascent: 800,
                descent: -200,
                cap_height: 700,
                step: 1000,
                bbox: [0, -200, 1000, 800],
                glyphs: Vec::new(),
                subset: vec![0; 101],
            },
            style: ipc_contract::types::TextBoxStyle {
                size: 12.0,
                color: ipc_contract::types::Rgb { r: 0, g: 0, b: 0 },
                align: ipc_contract::types::TextAlign::Left,
            },
            callout: None,
        });
        let a = sources.add(with_tb, []).unwrap();
        let history = [taking(a)];
        // The remaining room is big - 1, but we try to add big:
        assert_eq!(sources.add(file(big, 1, &[]), &history), Err(Full));
    }

    #[test]
    fn a_file_to_attach_shares_the_room_and_is_never_one_to_take_pages_from() {
        let attached = |len: usize| AttachedFile {
            name: "data.csv".to_owned(),
            bytes: vec![1; len],
        };
        let attaching = |file| Edit::AddAttachment { file };
        let mut sources = Sources::default();
        let pages = sources.add(file(10, 3, &[]), []).unwrap();
        let data = sources
            .add_attachment(attached(4), &[taking(pages)])
            .unwrap();
        assert_ne!(pages.0, data.0);
        assert_eq!(
            sources.attachment(data),
            Some(("data.csv".to_owned(), vec![1; 4]))
        );
        // Neither is found under the other kind's number.
        assert!(sources.get(SourceId(data.0)).is_none());
        assert_eq!(sources.attachment(AttachmentFileId(pages.0)), None);
        // It is kept while an edit attaches it, and says nothing in the banner.
        let history = [taking(pages), attaching(data)];
        let own = SecurityReport::default();
        assert_eq!(sources.security(&own, &history), own);
        let big = ipc_contract::limits::MAX_SOURCE_BYTES;
        let next = sources.add_attachment(attached(big), &history).unwrap();
        assert!(sources.attachment(data).is_some());
        let history = [taking(pages), attaching(data), attaching(next)];
        assert_eq!(sources.add(file(big, 1, &[]), &history), Err(Full));
        assert_eq!(sources.add_attachment(attached(big), &history), Err(Full));
        // Undone and replaced: its room is free again.
        assert!(
            sources
                .add_attachment(attached(big), &[taking(pages)])
                .is_ok()
        );
        assert!(sources.attachment(data).is_none());
    }

    #[test]
    fn the_banner_has_what_the_files_taken_from_had_and_what_the_file_has() {
        let mut sources = Sources::default();
        let a = sources
            .add(
                file(
                    1,
                    1,
                    &[(FindingKind::JavaScript, 2), (FindingKind::Launch, 1)],
                ),
                [],
            )
            .unwrap();
        let history = [taking(a)];
        let b = sources
            .add(file(1, 1, &[(FindingKind::JavaScript, 3)]), &history)
            .unwrap();
        let own = SecurityReport {
            findings: vec![SecurityFinding {
                kind: FindingKind::JavaScript,
                count: 1,
            }],
            scan_complete: true,
            remote_addresses: Vec::new(),
        };
        // Nothing taken: the file's own.
        assert_eq!(sources.security(&own, &[]), own);
        // Counted once for a file used twice, summed over the files and the document's own.
        let applied = [taking(a), taking(a), taking(b)];
        let report = sources.security(&own, &applied);
        let count = |kind| {
            report
                .findings
                .iter()
                .find(|finding| finding.kind == kind)
                .map(|finding| finding.count)
        };
        assert_eq!(count(FindingKind::JavaScript), Some(1 + 2 + 3));
        assert_eq!(count(FindingKind::Launch), Some(1));
        assert!(report.scan_complete);
        // A scan that did not finish is told on.
        let mut unfinished = file(1, 1, &[]);
        unfinished.security.scan_complete = false;
        let c = sources.add(unfinished, &[taking(a), taking(b)]).unwrap();
        assert!(!sources.security(&own, &[taking(c)]).scan_complete);
    }

    #[test]
    fn web_addresses_of_the_files_taken_from_come_after_the_documents_own() {
        let with = |addresses: &[&str]| {
            let mut source = file(1, 1, &[(FindingKind::RemoteFileSpec, 1)]);
            source.security.remote_addresses = addresses
                .iter()
                .map(|address| (*address).to_owned())
                .collect();
            source
        };
        let mut sources = Sources::default();
        let a = sources
            .add(with(&["https://a.example/", "https://own.example/"]), [])
            .unwrap();
        let b = sources
            .add(with(&["https://b.example/"]), &[taking(a)])
            .unwrap();
        let own = SecurityReport {
            findings: vec![],
            scan_complete: true,
            remote_addresses: vec!["https://own.example/".to_owned()],
        };
        let report = sources.security(&own, &[taking(a), taking(b)]);
        assert_eq!(
            report.remote_addresses,
            [
                "https://own.example/",
                "https://a.example/",
                "https://b.example/"
            ]
        );
        // The last edit undone: the others keep their places.
        let undone = sources.security(&own, &[taking(a)]);
        assert_eq!(undone.remote_addresses, report.remote_addresses[..2]);

        // No more than a document lists.
        let many: Vec<String> = (0..MAX_REMOTE_ADDRESSES)
            .map(|index| format!("https://many.example/{index}"))
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let c = sources.add(with(&many), &[taking(a), taking(b)]).unwrap();
        let full = sources.security(&own, &[taking(a), taking(b), taking(c)]);
        assert_eq!(full.remote_addresses.len(), MAX_REMOTE_ADDRESSES as usize);
        assert_eq!(full.remote_addresses[..3], report.remote_addresses);
    }
}
