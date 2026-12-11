import { useEffect, useState } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import {
  type AccessibilityCheckApi,
  defaultAccessibilityCheckApi,
} from "@/features/accessibility/api";
import { strings } from "@/i18n";
import { ipcErrorMessage } from "@/ipc/errors";
import {
  type AccessibilityCheckId,
  type AccessibilityCheckItem,
  type AccessibilityReport,
  type AccessibilityStatus,
  type DocumentId,
  LIMITS,
} from "@/ipc/generated/contract";

export type AccessibilityCheckDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  doc: DocumentId;
  api?: AccessibilityCheckApi;
  /** Jumps to a 1-based page number and closes the dialog. */
  onJumpToPage?: (page: number) => void;
};

type ContentProps = {
  doc: DocumentId;
  api: AccessibilityCheckApi;
  onJumpToPage?: (page: number) => void;
  onClose: () => void;
};

const PAGE_COUNT_CHECKS: ReadonlySet<AccessibilityCheckId> = new Set([
  "extractableText",
  "tabOrder",
]);

const ITEM_COUNT_CHECKS: ReadonlySet<AccessibilityCheckId> = new Set([
  "figureAltText",
  "formFieldDescriptions",
  "tableHeaders",
]);

function statusBadgeClass(status: AccessibilityStatus): string {
  switch (status) {
    case "pass":
      return "bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200 border-emerald-300 dark:border-emerald-800";
    case "fail":
      return "bg-red-100 text-red-900 dark:bg-red-950 dark:text-red-200 border-red-300 dark:border-red-800";
    case "unchecked":
      return "bg-amber-100 text-amber-950 dark:bg-amber-950 dark:text-amber-200 border-amber-300 dark:border-amber-800";
    case "notApplicable":
      return "bg-muted text-muted-foreground border-border";
  }
}

function formatFailureCount(
  item: AccessibilityCheckItem,
  t: typeof strings.accessibilityCheck,
): string | null {
  if (item.status !== "fail" || item.count <= 0) {
    return null;
  }
  if (PAGE_COUNT_CHECKS.has(item.id)) {
    return t.countPages(item.count);
  }
  if (ITEM_COUNT_CHECKS.has(item.id)) {
    return t.countItems(item.count);
  }
  return null;
}

function AccessibilityModalContent({ doc, api, onJumpToPage, onClose }: ContentProps) {
  const t = strings.accessibilityCheck;
  const [report, setReport] = useState<AccessibilityReport | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let active = true;
    api
      .checkAccessibility(doc)
      .then((res) => {
        if (active) {
          setReport(res);
          setLoading(false);
        }
      })
      .catch((err) => {
        if (active) {
          setError(ipcErrorMessage(err));
          setLoading(false);
        }
      });
    return () => {
      active = false;
    };
  }, [doc, api]);

  const counts = report?.items.reduce(
    (acc, item) => {
      acc[item.status] += 1;
      return acc;
    },
    { pass: 0, fail: 0, notApplicable: 0, unchecked: 0 } as Record<AccessibilityStatus, number>,
  );

  return (
    <>
      <DialogHeader>
        <DialogTitle>{t.title}</DialogTitle>
        <DialogDescription>{t.description}</DialogDescription>
      </DialogHeader>

      {loading && (
        <div role="status" className="py-8 text-center text-sm text-muted-foreground">
          {t.loading}
        </div>
      )}

      {error !== null && (
        <div role="alert" className="py-8 text-center text-sm text-destructive space-y-1">
          <p>{t.loadError}</p>
          {error !== "" && <p>{error}</p>}
        </div>
      )}

      {report && counts && (
        <div className="flex-1 overflow-y-auto space-y-3 py-1 pr-1">
          <p role="status" className="text-sm font-medium text-foreground">
            {t.summary(counts.pass, counts.fail, counts.notApplicable, counts.unchecked)}
          </p>

          <ul className="space-y-2" aria-label={t.title}>
            {report.items.map((item) => {
              const copy = t.items[item.id];
              const countLabel = formatFailureCount(item, t);
              return (
                <li
                  key={item.id}
                  data-check-id={item.id}
                  data-status={item.status}
                  className="rounded-md border p-3 space-y-1.5 text-sm"
                >
                  <div className="flex items-start justify-between gap-2">
                    <div className="font-medium text-foreground">{copy.name}</div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {countLabel !== null && (
                        <span className="text-xs font-mono text-muted-foreground">
                          {countLabel}
                        </span>
                      )}
                      <span
                        className={`inline-flex items-center rounded border px-1.5 py-0.5 text-xs font-medium ${statusBadgeClass(item.status)}`}
                      >
                        {t.status[item.status]}
                      </span>
                    </div>
                  </div>

                  <p className="text-xs text-muted-foreground">{copy.description}</p>

                  {item.status === "fail" && item.pages.length > 0 && (
                    <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                      <span className="text-xs text-muted-foreground">{t.pagesLabel}</span>
                      {item.pages.map((pageIndex) => {
                        const pageNum = pageIndex + 1;
                        return (
                          <Button
                            key={pageIndex}
                            type="button"
                            variant="outline"
                            size="sm"
                            className="h-6 px-2 text-xs"
                            aria-label={t.jumpToPageLabel(pageNum)}
                            onClick={() => {
                              onJumpToPage?.(pageNum);
                              onClose();
                            }}
                          >
                            {t.pageButton(pageNum)}
                          </Button>
                        );
                      })}
                      {item.pagesTruncated && (
                        <span className="text-xs text-muted-foreground">
                          {t.morePages(LIMITS.maxAccessibilityPages)}
                        </span>
                      )}
                    </div>
                  )}

                  {item.status === "fail" && (
                    <p className="text-xs text-foreground pt-0.5">
                      <span className="font-medium">{t.howToFixLabel}</span>
                      {copy.fix}
                    </p>
                  )}

                  {item.status === "unchecked" && (
                    <p className="text-xs text-amber-800 dark:text-amber-300 pt-0.5">
                      {t.uncheckedReason}
                    </p>
                  )}
                </li>
              );
            })}
          </ul>

          <section className="rounded-md border bg-muted/40 p-3 space-y-1 text-xs">
            <h3 className="font-semibold text-foreground">{t.manualTitle}</h3>
            <p className="text-muted-foreground">{t.manualNote}</p>
          </section>
        </div>
      )}

      <DialogFooter className="pt-2 border-t mt-auto">
        <Button type="button" variant="outline" onClick={onClose}>
          {t.close}
        </Button>
      </DialogFooter>
    </>
  );
}

export function AccessibilityCheckDialog({
  open,
  onOpenChange,
  doc,
  api = defaultAccessibilityCheckApi,
  onJumpToPage,
}: AccessibilityCheckDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85vh] sm:max-w-2xl flex flex-col overflow-hidden">
        {open && (
          <AccessibilityModalContent
            doc={doc}
            api={api}
            onJumpToPage={onJumpToPage}
            onClose={() => onOpenChange(false)}
          />
        )}
      </DialogContent>
    </Dialog>
  );
}
