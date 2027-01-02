// What importing form data will do, or why it cannot (B9-05, #905, ADR 0042). The page gets an
// opaque number for the import, counts, and the two file names: never a path or a value.
import { editFailure } from "@/features/saving/messages";
import { useState } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type {
  FormDataImportId,
  FormDataImportOutcome,
  FormDataSkipCounts,
} from "@/ipc/generated/contract";

export type VisibleFormDataImportOutcome = Exclude<FormDataImportOutcome, { kind: "cancelled" }>;

const SKIP_KEYS: ReadonlyArray<keyof FormDataSkipCounts> = [
  "unknownField",
  "hidden",
  "readOnly",
  "button",
  "signature",
  "password",
  "invalidValue",
];

/** The reasons fields were left out for, each with how many. */
function skipReasons(skipped: FormDataSkipCounts): string[] {
  return SKIP_KEYS.filter((key) => skipped[key] > 0).map((key) =>
    strings.importFormData.skipReasons[key](skipped[key]),
  );
}

function totalSkipped(skipped: FormDataSkipCounts): number {
  return SKIP_KEYS.reduce((total, key) => total + skipped[key], 0);
}

/** What the file has that is not filled in, or never read. */
function LeftOut({
  skipped,
  ignored,
  heading,
}: {
  skipped: FormDataSkipCounts;
  ignored: number;
  heading: (count: number) => string;
}) {
  const reasons = skipReasons(skipped);
  return (
    <div className="space-y-2 text-sm text-muted-foreground">
      {reasons.length > 0 && (
        <div className="space-y-1">
          <p>{heading(totalSkipped(skipped))}</p>
          <ul className="list-disc space-y-0.5 pl-5">
            {reasons.map((reason) => (
              <li key={reason}>{reason}</li>
            ))}
          </ul>
        </div>
      )}
      {ignored > 0 && <p>{strings.importFormData.ignored(ignored)}</p>}
    </div>
  );
}

export function ImportFormDataDialog({
  outcome,
  onClose,
  onConfirm,
  onFinished,
}: {
  outcome: VisibleFormDataImportOutcome | null;
  onClose: () => void;
  onConfirm: (importId: FormDataImportId) => Promise<void>;
  onFinished: (message: string) => void;
}) {
  const t = strings.importFormData;
  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState<string | null>(null);
  const [previous, setPrevious] = useState(outcome);
  // The last outcome stays while the dialog closes, so that it does not go blank first.
  const [displayed, setDisplayed] = useState(outcome);

  if (outcome !== previous) {
    setPrevious(outcome);
    setApplying(false);
    setApplyError(null);
    if (outcome !== null) setDisplayed(outcome);
  }
  const shown = outcome ?? displayed;

  const confirm = async () => {
    if (outcome?.kind !== "ready" || applying) return;
    setApplying(true);
    setApplyError(null);
    try {
      await onConfirm(outcome.import);
      const reasons = skipReasons(outcome.skipped);
      onClose();
      onFinished(
        t.done(outcome.count) +
          (reasons.length > 0 ? t.doneSkipped(totalSkipped(outcome.skipped), reasons) : ""),
      );
    } catch (error: unknown) {
      const code = errorCodeOf(error);
      setApplyError(
        code === "limitExceeded"
          ? strings.pages.saveFirst
          : code === "unknownDocument" || code === "invalidArgument"
            ? t.staleDocument
            : editFailure(error, t.failed),
      );
      setApplying(false);
    }
  };

  return (
    <Dialog open={outcome !== null} onOpenChange={(next) => !next && !applying && onClose()}>
      <DialogContent data-import-form-data-dialog="">
        {shown?.kind === "ready" && (
          <>
            <DialogHeader>
              <DialogTitle>{t.title}</DialogTitle>
              <DialogDescription>{t.description}</DialogDescription>
            </DialogHeader>
            <div className="space-y-3 text-sm">
              <p className="font-medium text-foreground">{t.readyCount(shown.count)}</p>
              <LeftOut skipped={shown.skipped} ignored={shown.ignored} heading={t.skippedTotal} />
              {shown.nameMismatch && shown.sourceName !== null && (
                <div
                  role="note"
                  className="rounded-md border border-amber-500/40 bg-amber-500/10 p-3 text-foreground"
                >
                  {t.nameMismatch(shown.sourceName, shown.documentName)}
                </div>
              )}
              {applyError && (
                <p role="alert" className="text-destructive">
                  {applyError}
                </p>
              )}
            </div>
            <DialogFooter>
              <Button type="button" variant="outline" onClick={onClose} disabled={applying}>
                {t.cancel}
              </Button>
              <Button type="button" onClick={() => void confirm()} disabled={applying}>
                {applying ? t.applying : shown.nameMismatch ? t.confirmAnyway : t.confirm}
              </Button>
            </DialogFooter>
          </>
        )}
        {shown?.kind === "empty" && (
          <>
            <DialogHeader>
              <DialogTitle>{t.emptyTitle}</DialogTitle>
              <DialogDescription>{t.emptyDescription}</DialogDescription>
            </DialogHeader>
            <LeftOut skipped={shown.skipped} ignored={shown.ignored} heading={t.skippedOnlyTotal} />
            <DialogFooter>
              <Button type="button" onClick={onClose}>
                {t.close}
              </Button>
            </DialogFooter>
          </>
        )}
        {shown?.kind === "refused" && (
          <>
            <DialogHeader>
              <DialogTitle>{t.refusedTitle}</DialogTitle>
              <DialogDescription>{t.refusedDescription}</DialogDescription>
            </DialogHeader>
            <p role="alert" className="text-sm text-destructive">
              {t.refusal[shown.reason]}
            </p>
            <DialogFooter>
              <Button type="button" onClick={onClose}>
                {t.close}
              </Button>
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
