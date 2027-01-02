//! The edits made to an open document since its file was read or last written (ADR 0013,
//! B2-05): the ones it has, in order, and the ones undone, which can be made again.
//!
//! Undo opens the document again from the bytes its worker keeps and applies all but the last
//! edit; redo applies the next one again. Once the document is written, the file is where
//! everything starts again: the history is emptied and the worker keeps the new file's bytes.
//!
//! The edits are kept as the page asked for them (`Edit`, validated): the ones applied are also
//! the crash recovery journal (B2-13, `recovery.rs`).

use ipc_contract::limits::MAX_UNDO_EDITS;
use ipc_contract::types::Edit;

#[derive(Debug, Default)]
pub struct History {
    /// Every edit since the file was read or last written. The first `applied` are in the
    /// document; the others were undone.
    edits: Vec<Edit>,
    applied: usize,
    /// Index in `applied()` of the first edit made on a written document (`stale`) that named an
    /// annotation, a form field or a bookmark by its object number (#1035). The crash recovery
    /// journal stops before it.
    first_old_number: Option<usize>,
}

impl History {
    /// Whether the document differs from its file: some edit is in it.
    pub fn unsaved(&self) -> bool {
        self.applied > 0
    }

    pub fn can_undo(&self) -> bool {
        self.applied > 0
    }

    pub fn can_redo(&self) -> bool {
        self.applied < self.edits.len()
    }

    /// Whether another edit is kept: at most `MAX_UNDO_EDITS` between two saves.
    pub fn has_room(&self) -> bool {
        self.applied < MAX_UNDO_EDITS as usize
    }

    /// The edits the document has, in order: to open its file again with them.
    pub fn applied(&self) -> &[Edit] {
        &self.edits[..self.applied]
    }

    /// Every edit kept: the ones the document has, and those undone, which can be made again.
    pub fn all(&self) -> &[Edit] {
        &self.edits
    }

    /// Index in `applied()` of the first edit made on a written document that named an
    /// annotation, a form field or a bookmark by its object number (#1035).
    pub fn first_old_number(&self) -> Option<usize> {
        self.first_old_number
    }

    /// `edit` was applied. What was undone can no longer be made again. `old_number` is what the
    /// worker reported on `WorkerResponse::Edited` (#1035).
    pub fn push(&mut self, edit: Edit, old_number: bool) {
        self.forget_undone();
        let index = self.applied;
        self.edits.push(edit);
        self.applied += 1;
        if old_number && self.first_old_number.is_none() {
            self.first_old_number = Some(index);
        }
    }

    /// The edits the document has once its last one is undone; `None` with nothing to undo.
    pub fn before_last(&self) -> Option<&[Edit]> {
        self.applied.checked_sub(1).map(|kept| &self.edits[..kept])
    }

    /// The last edit was undone. Undo opens the document again from its file and checks every
    /// remaining edit against it, so their numbers match the file again (#1035).
    pub fn undone(&mut self) {
        self.applied = self.applied.saturating_sub(1);
        self.first_old_number = None;
    }

    /// The document was opened again from its file (`Reopen`) with every applied edit verified
    /// to name the same objects as before (#1035).
    pub fn reopened(&mut self) {
        self.first_old_number = None;
    }

    /// What was undone can no longer be made again.
    pub fn forget_undone(&mut self) {
        self.edits.truncate(self.applied);
    }

    /// The edit to make again; `None` with nothing undone.
    pub fn next(&self) -> Option<&Edit> {
        self.edits.get(self.applied)
    }

    /// The edit from `next` was made again. `old_number` is what the worker reported on
    /// `WorkerResponse::Edited` (#1035).
    pub fn redone(&mut self, old_number: bool) {
        if self.applied < self.edits.len() {
            if old_number && self.first_old_number.is_none() {
                self.first_old_number = Some(self.applied);
            }
            self.applied += 1;
        }
    }

    /// The document was written to its file, which now has every edit: nothing to undo or redo.
    pub fn saved(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delete(page: u32) -> Edit {
        Edit::DeletePages { pages: vec![page] }
    }

    #[test]
    fn undo_and_redo_go_back_and_forth_through_the_edits() {
        let mut history = History::default();
        assert!(!history.unsaved() && !history.can_undo() && !history.can_redo());
        history.push(delete(1), false);
        history.push(delete(2), false);
        assert_eq!(history.before_last(), Some(&[delete(1)][..]));
        history.undone();
        assert_eq!(history.applied(), [delete(1)]);
        assert_eq!(history.next(), Some(&delete(2)));
        history.undone();
        // Back to the file: nothing unsaved, both can be made again.
        assert!(!history.unsaved() && !history.can_undo() && history.can_redo());
        assert_eq!(history.before_last(), None);
        history.redone(false);
        assert_eq!(history.applied(), [delete(1)]);
        assert!(history.unsaved());
    }

    #[test]
    fn a_new_edit_drops_what_was_undone() {
        let mut history = History::default();
        history.push(delete(1), false);
        history.push(delete(2), false);
        history.undone();
        history.push(delete(3), false);
        assert_eq!(history.applied(), [delete(1), delete(3)]);
        assert!(!history.can_redo());
    }

    #[test]
    fn what_was_undone_can_be_forgotten_and_the_rest_stays() {
        let mut history = History::default();
        history.push(delete(1), false);
        history.push(delete(2), false);
        history.undone();
        history.forget_undone();
        assert_eq!(history.applied(), [delete(1)]);
        assert!(history.can_undo() && !history.can_redo());
    }

    #[test]
    fn saving_starts_over_and_edits_are_bounded() {
        let mut history = History::default();
        for _ in 0..MAX_UNDO_EDITS {
            assert!(history.has_room());
            history.push(delete(0), false);
        }
        assert!(!history.has_room());
        history.saved();
        assert!(history.has_room() && !history.unsaved() && !history.can_redo());
    }

    #[test]
    fn first_old_number_tracks_push_redo_undo_reopen_forget_and_save() {
        let mut history = History::default();
        assert_eq!(history.first_old_number(), None);

        // Keeps the index of the first old-number edit only.
        history.push(delete(0), false);
        assert_eq!(history.first_old_number(), None);
        history.push(delete(1), true);
        assert_eq!(history.first_old_number(), Some(1));
        history.push(delete(2), true);
        assert_eq!(history.first_old_number(), Some(1));

        // Undo reopens from the file and clears the record.
        history.undone();
        assert_eq!(history.first_old_number(), None);

        // Redo records when the worker reports `old_number = true`, and keeps the earliest.
        history.redone(true);
        assert_eq!(history.first_old_number(), Some(2));
        history.undone();
        history.undone();
        assert_eq!(history.first_old_number(), None);
        history.redone(false);
        assert_eq!(history.first_old_number(), None);
        history.redone(true);
        assert_eq!(history.first_old_number(), Some(2));

        // `forget_undone` keeps an applied old-number record intact.
        history.forget_undone();
        assert_eq!(history.first_old_number(), Some(2));

        // A second `redone(true)` keeps the earlier index, and `redone(true)` with nothing to redo
        // does not set it.
        history.undone();
        history.undone();
        assert_eq!(history.first_old_number(), None);
        history.redone(true);
        assert_eq!(history.first_old_number(), Some(1));
        history.redone(true);
        assert_eq!(history.first_old_number(), Some(1));
        history.reopened();
        history.redone(true);
        assert_eq!(history.first_old_number(), None);
        assert_eq!(history.applied().len(), 3);

        // `saved` clears everything.
        history.push(delete(3), true);
        assert_eq!(history.first_old_number(), Some(3));
        history.saved();
        assert_eq!(history.first_old_number(), None);
    }
}
