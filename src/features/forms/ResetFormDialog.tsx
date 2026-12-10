// Resetting the form back to its default values (B8-02, Issue #832): asked first, and undoable.

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { strings } from "@/i18n";

const t = strings.forms.resetDialog;

type ResetFormDialogProps = {
  /** Number of fillable fields that will be reset or cleared. */
  count: number;
  onConfirm: () => void;
  onCancel: () => void;
};

/** Shown while it is mounted: the shell mounts it when asked, and unmounts it when done. */
export function ResetFormDialog({ count, onConfirm, onCancel }: ResetFormDialogProps) {
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.description(count)}</DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button variant="outline" onClick={onCancel}>
            {t.cancel}
          </Button>
          <Button autoFocus onClick={onConfirm}>
            {t.confirm}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
