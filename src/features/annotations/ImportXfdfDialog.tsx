// Confirmation and result dialog for importing annotations from an XFDF file (B5-10, #447, ADR 0033).
// The frontend only receives opaque import ids, counts, skip reason totals, and cleaned display names:
// never paths, raw XML, or annotation payloads.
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
import type { AnnotationImportId, XfdfImportOutcome, XfdfSkipCounts } from "@/ipc/generated/contract";

export type VisibleXfdfImportOutcome = Exclude<XfdfImportOutcome, { kind: "cancelled" }>;

type ImportXfdfDialogProps = {
  outcome: VisibleXfdfImportOutcome | null;
  onClose: () => void;
  onConfirm: (importId: AnnotationImportId) => Promise<void>;
  onFinished: (message: string) => void;
};

const SKIP_KEYS: ReadonlyArray<keyof XfdfSkipCounts> = [
  "unsupportedKind",
  "reply",
  "pageOutOfRange",
  "invalidGeometry",
  "exceedsLimit",
  "fontUnavailable",
];

function totalSkippedOf(skipped: XfdfSkipCounts): number {
  return (
    skipped.unsupportedKind +
    skipped.reply +
    skipped.pageOutOfRange +
    skipped.invalidGeometry +
    skipped.exceedsLimit +
    skipped.fontUnavailable
  );
}

function SkipBreakdown({ skipped, heading }: { skipped: XfdfSkipCounts; heading: string }) {
  const t = strings.importXfdf;
  const rows = SKIP_KEYS.filter((key) => skipped[key] > 0);
  if (rows.length === 0) return null;
  return (
    <div className="space-y-1 text-sm text-muted-foreground">
      <p>{heading}</p>
      <ul className="list-disc space-y-0.5 pl-5">
        {rows.map((key) => (
          <li key={key}>{t.skipReasons[key](skipped[key])}</li>
        ))}
      </ul>
    </div>
  );
}

export function ImportXfdfDialog({
  outcome,
  onClose,
  onConfirm,
  onFinished,
}: ImportXfdfDialogProps) {
  const t = strings.importXfdf;
  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState<string | null>(null);
  const [prevOutcome, setPrevOutcome] = useState<VisibleXfdfImportOutcome | null>(outcome);
  // Keep the last non-null outcome rendered during the dialog's close transition so the popup
  // does not flash blank or lose its accessible title before unmounting.
  const [displayed, setDisplayed] = useState<VisibleXfdfImportOutcome | null>(outcome);

  if (outcome !== prevOutcome) {
    setPrevOutcome(outcome);
    setApplying(false);
    setApplyError(null);
    if (outcome !== null) {
      setDisplayed(outcome);
    }
  }

  const open = outcome !== null;
  const shown = outcome ?? displayed;

  const confirm = async () => {
    if (!outcome || outcome.kind !== "ready" || applying) return;
    setApplying(true);
    setApplyError(null);
    try {
      await onConfirm(outcome.import);
      const totalSkipped = totalSkippedOf(outcome.skipped);
      let message = t.done(outcome.count);
      if (totalSkipped > 0) {
        message += t.doneSkipped(totalSkipped);
      }
      if (outcome.styleAdjusted > 0) {
        message += t.doneStyleAdjusted(outcome.styleAdjusted);
      }
      onClose();
      onFinished(message);
    } catch (error: unknown) {
      const code = errorCodeOf(error);
      if (code === "limitExceeded") {
        setApplyError(strings.pages.saveFirst);
      } else if (code === "unknownDocument" || code === "invalidArgument") {
        setApplyError(t.staleDocument);
      } else {
        setApplyError(editFailure(error, t.failed));
      }
      setApplying(false);
    }
  };

  return (
    <Dialog open={open} onOpenChange={(next) => !next && !applying && onClose()}>
      <DialogContent data-import-xfdf-dialog="">
        {shown?.kind === "ready" && (
          <>
            <DialogHeader>
              <DialogTitle>{t.title}</DialogTitle>
              <DialogDescription>{t.description}</DialogDescription>
            </DialogHeader>
            <div className="space-y-3 text-sm">
              <p className="font-medium text-foreground">{t.readyCount(shown.count)}</p>
              {shown.styleAdjusted > 0 && (
                <p className="text-muted-foreground">{t.styleAdjusted(shown.styleAdjusted)}</p>
              )}
              {totalSkippedOf(shown.skipped) > 0 && (
                <SkipBreakdown
                  skipped={shown.skipped}
                  heading={t.skippedTotal(totalSkippedOf(shown.skipped))}
                />
              )}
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
              <Button type="button" onClick={confirm} disabled={applying}>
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
            {totalSkippedOf(shown.skipped) > 0 && (
              <SkipBreakdown
                skipped={shown.skipped}
                heading={t.skippedOnlyTotal(totalSkippedOf(shown.skipped))}
              />
            )}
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
