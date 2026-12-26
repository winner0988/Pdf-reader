// Making a PDF of blank pages (B10-02): their size, which way round they are and how many. Where
// the PDF goes is asked by the main process, in the system's dialog.

import { type FormEvent, useId, useState } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { CreateApi } from "@/features/create/api";
import { blankFailure } from "@/features/create/messages";
import { strings } from "@/i18n";
import { type BlankPageSize, LIMITS, type PageOrientation } from "@/ipc/generated/contract";

const t = strings.createBlank;

const SIZES: BlankPageSize[] = ["a4", "a3", "a5", "letter", "legal"];
const ORIENTATIONS: PageOrientation[] = ["portrait", "landscape"];

/** The number of pages typed, or null if it is none that a blank document can have. */
function pagesOf(typed: string): number | null {
  if (!/^\d+$/.test(typed.trim())) return null;
  const pages = Number(typed);
  return pages >= 1 && pages <= LIMITS.maxBlankPages ? pages : null;
}

type BlankPdfDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  api: CreateApi;
  /** Told once the PDF is made (and open in a tab). */
  onFinished: (message: string) => void;
};

export function BlankPdfDialog({ open, onOpenChange, api, onFinished }: BlankPdfDialogProps) {
  const [size, setSize] = useState<BlankPageSize>("a4");
  const [orientation, setOrientation] = useState<PageOrientation>("portrait");
  const [typed, setTyped] = useState("1");
  const [running, setRunning] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const formId = useId();
  const sizeId = useId();
  const pagesId = useId();
  const pagesNoteId = useId();
  const orientationName = useId();

  // Every time it opens, it starts over.
  const [wasOpen, setWasOpen] = useState(open);
  if (open !== wasOpen) {
    setWasOpen(open);
    if (open) {
      setSize("a4");
      setOrientation("portrait");
      setTyped("1");
      setProblem(null);
    }
  }

  const pages = pagesOf(typed);

  const start = (event: FormEvent) => {
    event.preventDefault();
    if (pages === null || running) return;
    setRunning(true);
    setProblem(null);
    api.createBlankPdf({ size, orientation, pages }).then(
      (created) => {
        setRunning(false);
        // Null: the user closed the system's dialog; this one stays for another try.
        if (created) {
          onOpenChange(false);
          onFinished(strings.create.done(created.pages));
        }
      },
      (failure: unknown) => {
        setRunning(false);
        setProblem(blankFailure(failure));
      },
    );
  };

  return (
    <Dialog open={open} onOpenChange={(next) => !running && onOpenChange(next)}>
      <DialogContent className="max-h-[85vh] overflow-auto sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t.title}</DialogTitle>
          <DialogDescription>{t.description}</DialogDescription>
        </DialogHeader>
        <form id={formId} noValidate onSubmit={start} className="grid gap-4 text-sm">
          <div className="grid gap-1">
            <label htmlFor={sizeId} className="font-medium">
              {t.size}
            </label>
            <select
              id={sizeId}
              className="h-8 rounded-md border border-input bg-background px-2 disabled:opacity-50"
              disabled={running}
              value={size}
              onChange={(event) => setSize(event.target.value as BlankPageSize)}
            >
              {SIZES.map((each) => (
                <option key={each} value={each}>
                  {t.sizes[each]}
                </option>
              ))}
            </select>
          </div>
          <fieldset disabled={running} className="grid gap-1">
            <legend className="mb-1 font-medium">{t.orientation}</legend>
            <div className="flex gap-4">
              {ORIENTATIONS.map((each) => (
                <label key={each} className="flex items-center gap-2">
                  <input
                    type="radio"
                    name={orientationName}
                    checked={orientation === each}
                    onChange={() => setOrientation(each)}
                  />
                  {t.orientations[each]}
                </label>
              ))}
            </div>
          </fieldset>
          <div className="grid gap-1">
            <label htmlFor={pagesId} className="font-medium">
              {t.pages}
            </label>
            <input
              id={pagesId}
              type="number"
              min={1}
              max={LIMITS.maxBlankPages}
              step={1}
              className="h-8 rounded-md border bg-background px-2 disabled:opacity-50"
              disabled={running}
              value={typed}
              aria-invalid={pages === null}
              aria-describedby={pagesNoteId}
              onChange={(event) => setTyped(event.target.value)}
            />
            <p
              id={pagesNoteId}
              className={pages === null ? "text-xs text-destructive" : "text-xs text-muted-foreground"}
            >
              {t.pagesNote(LIMITS.maxBlankPages)}
            </p>
          </div>
        </form>
        {running && (
          <p role="status" className="text-sm">
            {strings.create.running}
          </p>
        )}
        {problem !== null && (
          <p role="alert" className="text-sm text-destructive">
            {problem}
          </p>
        )}
        <DialogFooter>
          <Button variant="outline" disabled={running} onClick={() => onOpenChange(false)}>
            {strings.create.cancel}
          </Button>
          <Button type="submit" form={formId} disabled={running || pages === null}>
            {t.start}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
