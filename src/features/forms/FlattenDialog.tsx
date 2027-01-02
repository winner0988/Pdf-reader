// Turning the form (B2-09) or the annotations (B12-01) into page content: asked first, because
// they go for good.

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

type FlattenDialogProps = {
  /** What is flattened. */
  what: "form" | "annotations";
  /** Flattens, and then asks where to save the result. */
  onConfirm: () => void;
  onCancel: () => void;
};

/** Shown while it is mounted: the shell mounts it when asked, and unmounts it when done. */
export function FlattenDialog({ what, onConfirm, onCancel }: FlattenDialogProps) {
  const t = what === "form" ? strings.forms.flattenDialog : strings.annotations.flattenDialog;
  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.description}</DialogDescription>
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
