// Dialog for combining multiple PDFs into a new file with one bookmark per source
// (B5-03, #440, ADR 0032).

import { ArrowDown, ArrowUp, GripVertical, Plus, Trash2 } from "lucide-react";
import { useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { MergeApi } from "@/features/merge/api";
import { mergeFailure, mergeSkipReason } from "@/features/merge/messages";
import {
  computeMergeWarnings,
  moveEntry,
  reorderByIds,
  validateBookmarkTitle,
  type MergeListEntry,
} from "@/features/merge/model";
import { SourcePasswordDialog } from "@/features/thumbnails/SourcePasswordDialog";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import {
  LIMITS,
  type MergeAddOutcome,
  type MergePasswordPrompt,
  type MergeProgressEvent,
  type MergeSkippedSource,
  type MergeSourceId,
} from "@/ipc/generated/contract";

const t = strings.mergeMany;

type MergePdfsDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  api: MergeApi;
  /** Called once the merged PDF is written and opened in a new tab. */
  onFinished: (message: string, sensitiveMarkFailed: boolean) => void;
};

type Phase = "starting" | "idle" | "adding" | "merging" | "cancelling";

export function MergePdfsDialog({ open, onOpenChange, api, onFinished }: MergePdfsDialogProps) {
  if (!open) return null;
  return <MergePdfsDialogBody onOpenChange={onOpenChange} api={api} onFinished={onFinished} />;
}

function MergePdfsDialogBody({
  onOpenChange,
  api,
  onFinished,
}: Omit<MergePdfsDialogProps, "open">) {
  const [entries, setEntries] = useState<MergeListEntry[]>([]);
  const [selectedId, setSelectedId] = useState<MergeSourceId | null>(null);
  const [includeSourceBookmark, setIncludeSourceBookmark] = useState(true);
  const [sensitiveChoice, setSensitiveChoice] = useState<boolean | null>(null);
  const [phase, setPhase] = useState<Phase>("starting");
  const [progress, setProgress] = useState<MergeProgressEvent | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [skipped, setSkipped] = useState<MergeSkippedSource[]>([]);
  const [passwordPrompt, setPasswordPrompt] = useState<MergePasswordPrompt | null>(null);
  const [announcement, setAnnouncement] = useState("");
  const [draggedId, setDraggedId] = useState<MergeSourceId | null>(null);

  const addButtonRef = useRef<HTMLButtonElement | null>(null);
  const rowRefs = useRef<Map<MergeSourceId, HTMLLIElement>>(new Map());
  const sessionActiveRef = useRef(false);

  const bookmarkCheckboxId = useId();
  const bookmarkNoteId = useId();
  const sensitiveCheckboxId = useId();
  const sensitiveNoteId = useId();
  const warningsHeadingId = useId();

  // Start a fresh merge worker when the dialog mounts; stop it when closed or unmounted.
  useEffect(() => {
    let cancelled = false;

    api.start().then(
      () => {
        if (cancelled) {
          api.cancel().catch(() => {});
          return;
        }
        sessionActiveRef.current = true;
        setPhase("idle");
      },
      (failure: unknown) => {
        if (cancelled) return;
        setPhase("idle");
        setProblem(mergeFailure(failure));
      },
    );

    return () => {
      cancelled = true;
      if (sessionActiveRef.current) {
        sessionActiveRef.current = false;
        api.cancel().catch(() => {});
      }
    };
  }, [api]);

  const warnings = useMemo(
    () => computeMergeWarnings(entries, includeSourceBookmark),
    [entries, includeSourceBookmark],
  );

  // Auto-check "mark as sensitive" when any source is sensitive unless the user changed it.
  const hasSensitiveSource = warnings.sensitiveNames.length > 0;
  const markSensitive = sensitiveChoice ?? hasSensitiveSource;

  const titleValidations = useMemo(
    () => entries.map((entry) => validateBookmarkTitle(entry.title)),
    [entries],
  );
  const hasInvalidTitle =
    includeSourceBookmark && titleValidations.some((v) => v.error !== null);

  const selectedIndex =
    selectedId !== null ? entries.findIndex((entry) => entry.source.id === selectedId) : -1;
  const busy = phase !== "idle";
  const canMoveUp = !busy && selectedIndex > 0;
  const canMoveDown = !busy && selectedIndex >= 0 && selectedIndex < entries.length - 1;
  const canAdd = !busy && entries.length < LIMITS.maxMergeSources && passwordPrompt === null;
  const canMerge =
    !busy &&
    passwordPrompt === null &&
    entries.length >= 2 &&
    !hasInvalidTitle &&
    !warnings.exceedsMaxPages;

  const applyAddOutcome = (outcome: MergeAddOutcome | null) => {
    if (!outcome) return;
    if (outcome.added.length > 0) {
      const nextEntries = outcome.added.map((source) => ({
        source,
        title: source.defaultTitle,
      }));
      setEntries((prev) => [...prev, ...nextEntries]);
      setSelectedId((prev) => prev ?? outcome.added[0]!.id);
    }
    if (outcome.skipped.length > 0) {
      setSkipped((prev) => [...prev, ...outcome.skipped]);
    }
    setPasswordPrompt(outcome.needsPassword);
  };

  const handleAddFiles = () => {
    if (!canAdd) return;
    setPhase("adding");
    setProblem(null);
    setSkipped([]);
    api.addSources().then(
      (outcome) => {
        setPhase("idle");
        applyAddOutcome(outcome);
      },
      (failure: unknown) => {
        setPhase("idle");
        setProblem(mergeFailure(failure));
      },
    );
  };

  const handlePasswordSubmit = (password: string) => {
    setPhase("adding");
    setProblem(null);
    api.unlockSource(password).then(
      (outcome) => {
        setPhase("idle");
        applyAddOutcome(outcome);
      },
      (failure: unknown) => {
        setPhase("idle");
        setPasswordPrompt(null);
        setProblem(mergeFailure(failure));
      },
    );
  };

  const handlePasswordCancel = () => {
    setPhase("adding");
    setProblem(null);
    api.unlockSource(null).then(
      (outcome) => {
        setPhase("idle");
        applyAddOutcome(outcome);
      },
      (failure: unknown) => {
        setPhase("idle");
        setPasswordPrompt(null);
        setProblem(mergeFailure(failure));
      },
    );
  };

  const handleRemove = (index: number) => {
    const entry = entries[index];
    if (!entry || busy) return;
    const id = entry.source.id;
    const name = entry.source.displayName;
    const nextList = entries.filter((_, i) => i !== index);
    const nextFocusId =
      nextList[index]?.source.id ?? nextList[index - 1]?.source.id ?? null;

    setPhase("adding");
    setProblem(null);
    api.removeSource(id).then(
      () => {
        setPhase("idle");
        setEntries(nextList);
        setSelectedId((prev) => (prev === id ? nextFocusId : prev));
        setAnnouncement(t.removedAnnounce(name));
        requestAnimationFrame(() => {
          if (nextFocusId !== null) {
            rowRefs.current.get(nextFocusId)?.focus();
          } else {
            addButtonRef.current?.focus();
          }
        });
      },
      (failure: unknown) => {
        setPhase("idle");
        setProblem(mergeFailure(failure));
      },
    );
  };

  const moveAt = (fromIndex: number, toIndex: number) => {
    if (busy || fromIndex === toIndex || toIndex < 0 || toIndex >= entries.length) return;
    const moved = entries[fromIndex]!;
    const next = moveEntry(entries, fromIndex, toIndex);
    setEntries(next);
    setSelectedId(moved.source.id);
    setAnnouncement(t.movedAnnounce(moved.source.displayName, toIndex + 1, next.length));
  };

  const handleRowKeyDown = (index: number, event: KeyboardEvent<HTMLLIElement>) => {
    if (busy) return;
    if (event.altKey && event.key === "ArrowUp") {
      event.preventDefault();
      if (index > 0) {
        const id = entries[index]!.source.id;
        moveAt(index, index - 1);
        requestAnimationFrame(() => {
          if (document.activeElement?.tagName !== "INPUT") {
            rowRefs.current.get(id)?.focus();
          }
        });
      }
    } else if (event.altKey && event.key === "ArrowDown") {
      event.preventDefault();
      if (index < entries.length - 1) {
        const id = entries[index]!.source.id;
        moveAt(index, index + 1);
        requestAnimationFrame(() => {
          if (document.activeElement?.tagName !== "INPUT") {
            rowRefs.current.get(id)?.focus();
          }
        });
      }
    }
  };

  const handleMerge = () => {
    if (!canMerge) return;
    setPhase("merging");
    setProgress(null);
    setProblem(null);
    setSkipped([]);

    const args = {
      sources: entries.map((entry, idx) => ({
        source: entry.source.id,
        title: includeSourceBookmark ? titleValidations[idx]!.cleaned : entry.title,
      })),
      includeSourceBookmark,
      markSensitive: hasSensitiveSource && markSensitive,
    };

    api
      .runMerge(args, (event) => {
        setProgress(event);
      })
      .then(
        (result) => {
          setPhase("idle");
          setProgress(null);
          if (result === null) {
            // Save dialog cancelled; stay open.
            return;
          }
          // Merge completed: main process has already stopped the dedicated worker.
          sessionActiveRef.current = false;
          onOpenChange(false);
          onFinished(
            result.sensitiveMarkFailed ? t.sensitiveMarkFailed : t.done(result.pages),
            result.sensitiveMarkFailed,
          );
        },
        (failure: unknown) => {
          setPhase("idle");
          setProgress(null);
          const code = errorCodeOf(failure);
          if (code === "workerCrashed" || code === "workerTimeout" || code === "protocolViolation") {
            sessionActiveRef.current = false;
          }
          setProblem(mergeFailure(failure));
        },
      );
  };

  const handleCancelMerge = () => {
    if (phase === "merging") {
      setPhase("cancelling");
      api.cancel().catch(() => {});
    } else if (phase === "idle") {
      onOpenChange(false);
    }
  };

  const hasAnyWarning =
    warnings.encryptedNames.length > 0 ||
    warnings.signedNames.length > 0 ||
    warnings.sensitiveNames.length > 0 ||
    warnings.layerNames.length > 0 ||
    warnings.droppedOutlineNames.length > 0 ||
    warnings.exceedsMaxPages;

  const progressText =
    phase === "cancelling"
      ? t.cancelling
      : progress?.kind === "appending"
        ? t.progressAppending(progress.current, progress.total)
        : progress?.kind === "writing"
          ? t.progressWriting
          : phase === "merging"
            ? t.progressWriting
            : null;

  return (
    <>
      <Dialog
        open
        onOpenChange={(next) => {
          if (!next && (phase === "merging" || phase === "cancelling" || passwordPrompt !== null)) {
            return;
          }
          onOpenChange(next);
        }}
      >
        <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{t.title}</DialogTitle>
            <DialogDescription>{t.description}</DialogDescription>
          </DialogHeader>

          <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto pr-1 text-sm">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-2">
                <Button
                  ref={addButtonRef}
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={!canAdd}
                  onClick={handleAddFiles}
                >
                  <Plus className="size-4" aria-hidden="true" />
                  {t.addFiles}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={!canMoveUp}
                  onClick={() => moveAt(selectedIndex, selectedIndex - 1)}
                >
                  <ArrowUp className="size-4" aria-hidden="true" />
                  {t.moveUp}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={!canMoveDown}
                  onClick={() => moveAt(selectedIndex, selectedIndex + 1)}
                >
                  <ArrowDown className="size-4" aria-hidden="true" />
                  {t.moveDown}
                </Button>
              </div>
              <span className="text-xs text-muted-foreground">{t.limits}</span>
            </div>

            {entries.length === 0 ? (
              <p className="rounded-md border border-dashed px-4 py-8 text-center text-muted-foreground">
                {t.empty}
              </p>
            ) : (
              <div className="space-y-1">
                <p className="text-xs text-muted-foreground">{t.reorderHint}</p>
                <ul
                  aria-label={t.listLabel}
                  className="divide-y rounded-md border bg-background"
                >
                  {entries.map((entry, index) => {
                    const { source } = entry;
                    const isSelected = source.id === selectedId;
                    const titleError = includeSourceBookmark ? titleValidations[index]!.error : null;
                    return (
                      <li
                        key={source.id}
                        ref={(el) => {
                          if (el) rowRefs.current.set(source.id, el);
                          else rowRefs.current.delete(source.id);
                        }}
                        tabIndex={0}
                        draggable={!busy}
                        onClick={() => setSelectedId(source.id)}
                        onFocus={() => setSelectedId(source.id)}
                        onKeyDown={(e) => handleRowKeyDown(index, e)}
                        onDragStart={(e) => {
                          if (busy) return;
                          setDraggedId(source.id);
                          e.dataTransfer.effectAllowed = "move";
                          e.dataTransfer.setData("text/plain", String(source.id));
                        }}
                        onDragOver={(e) => {
                          if (busy || draggedId === null) return;
                          e.preventDefault();
                          e.dataTransfer.dropEffect = "move";
                        }}
                        onDrop={(e) => {
                          e.preventDefault();
                          if (busy || draggedId === null || draggedId === source.id) return;
                          const next = reorderByIds(entries, draggedId, source.id);
                          setEntries(next);
                          const movedIdx = next.findIndex((item) => item.source.id === draggedId);
                          if (movedIdx >= 0) {
                            setAnnouncement(
                              t.movedAnnounce(
                                next[movedIdx]!.source.displayName,
                                movedIdx + 1,
                                next.length,
                              ),
                            );
                          }
                          setDraggedId(null);
                        }}
                        onDragEnd={() => setDraggedId(null)}
                        data-selected={isSelected || undefined}
                        className={`flex items-start gap-2 px-2.5 py-2 outline-none focus-visible:ring-2 focus-visible:ring-ring ${
                          isSelected ? "bg-muted/60" : ""
                        }`}
                      >
                        <GripVertical
                          className="mt-1.5 size-4 shrink-0 cursor-grab text-muted-foreground"
                          aria-hidden="true"
                        />
                        <div className="min-w-0 flex-1 space-y-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="truncate font-medium">{source.displayName}</span>
                            <span className="shrink-0 text-xs text-muted-foreground">
                              {t.pagesCount(source.pages)}
                            </span>
                            {source.hasUnsavedChanges && (
                              <span className="rounded bg-amber-500/15 px-1.5 py-0.5 text-xs text-amber-800 dark:text-amber-200">
                                {t.unsavedBadge}
                              </span>
                            )}
                          </div>
                          <div>
                            <input
                              type="text"
                              aria-label={t.bookmarkTitleLabel(source.displayName)}
                              aria-invalid={titleError !== null}
                              disabled={busy || !includeSourceBookmark}
                              value={entry.title}
                              onChange={(e) => {
                                const value = e.target.value;
                                setEntries((prev) =>
                                  prev.map((item, i) =>
                                    i === index ? { ...item, title: value } : item,
                                  ),
                                );
                              }}
                              className="h-7 w-full rounded border bg-background px-2 text-xs disabled:opacity-50 aria-invalid:border-destructive"
                            />
                            {titleError === "blank" && (
                              <p className="mt-0.5 text-xs text-destructive">
                                {t.bookmarkTitleBlank}
                              </p>
                            )}
                            {titleError === "tooLong" && (
                              <p className="mt-0.5 text-xs text-destructive">
                                {t.bookmarkTitleTooLong}
                              </p>
                            )}
                          </div>
                        </div>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          disabled={busy}
                          aria-label={t.remove(source.displayName)}
                          onClick={(e) => {
                            e.stopPropagation();
                            handleRemove(index);
                          }}
                          className="mt-0.5 size-7 shrink-0"
                        >
                          <Trash2 className="size-4" aria-hidden="true" />
                        </Button>
                      </li>
                    );
                  })}
                </ul>
                <p className="text-right text-xs font-medium text-muted-foreground">
                  {t.totalSummary(entries.length, warnings.totalPages)}
                </p>
              </div>
            )}

            <div className="space-y-2 rounded-md border bg-muted/30 p-3">
              <div className="flex items-start gap-2">
                <input
                  id={bookmarkCheckboxId}
                  type="checkbox"
                  checked={includeSourceBookmark}
                  disabled={busy}
                  aria-describedby={bookmarkNoteId}
                  onChange={(e) => setIncludeSourceBookmark(e.target.checked)}
                  className="mt-0.5 size-4"
                />
                <div className="space-y-0.5">
                  <label htmlFor={bookmarkCheckboxId} className="font-medium">
                    {t.includeSourceBookmark}
                  </label>
                  <p id={bookmarkNoteId} className="text-xs text-muted-foreground">
                    {t.includeSourceBookmarkNote}
                  </p>
                </div>
              </div>

              {hasSensitiveSource && (
                <div className="flex items-start gap-2 border-t pt-2">
                  <input
                    id={sensitiveCheckboxId}
                    type="checkbox"
                    checked={markSensitive}
                    disabled={busy}
                    aria-describedby={sensitiveNoteId}
                    onChange={(e) => {
                      setSensitiveChoice(e.target.checked);
                    }}
                    className="mt-0.5 size-4"
                  />
                  <div className="space-y-0.5">
                    <label htmlFor={sensitiveCheckboxId} className="font-medium">
                      {t.markSensitive}
                    </label>
                    <p id={sensitiveNoteId} className="text-xs text-muted-foreground">
                      {t.markSensitiveNote}
                    </p>
                  </div>
                </div>
              )}
            </div>

            {hasAnyWarning && (
              <section
                aria-labelledby={warningsHeadingId}
                className="space-y-1 rounded-md border border-amber-500/40 bg-amber-500/10 p-3 text-xs"
              >
                <h3 id={warningsHeadingId} className="font-semibold">
                  {t.warningsTitle}
                </h3>
                <ul className="list-disc space-y-1 pl-4">
                  {warnings.exceedsMaxPages && (
                    <li className="font-medium text-destructive">
                      {t.warningTooManyPages(LIMITS.maxPageCount)}
                    </li>
                  )}
                  {warnings.encryptedNames.length > 0 && (
                    <li>{t.warningEncrypted(warnings.encryptedNames.join(t.listSeparator))}</li>
                  )}
                  {warnings.signedNames.length > 0 && (
                    <li>{t.warningSigned(warnings.signedNames.join(t.listSeparator))}</li>
                  )}
                  {warnings.sensitiveNames.length > 0 && (
                    <li>{t.warningSensitive(warnings.sensitiveNames.join(t.listSeparator))}</li>
                  )}
                  {warnings.layerNames.length > 0 && (
                    <li>{t.warningLayers(warnings.layerNames.join(t.listSeparator))}</li>
                  )}
                  {warnings.droppedOutlineNames.length > 0 && (
                    <li>{t.warningDroppedOutline(warnings.droppedOutlineNames.join(t.listSeparator))}</li>
                  )}
                </ul>
              </section>
            )}

            {skipped.length > 0 && (
              <div role="alert" className="space-y-1 rounded-md border border-destructive/40 bg-destructive/10 p-3 text-xs text-destructive">
                <p className="font-medium">{t.skippedTitle}</p>
                <ul className="list-disc space-y-0.5 pl-4">
                  {skipped.map((item, idx) => (
                    <li key={`${item.displayName}-${idx}`}>
                      {t.skippedItem(item.displayName, mergeSkipReason(item.code))}
                    </li>
                  ))}
                </ul>
              </div>
            )}

            {progressText && (
              <p role="status" className="text-sm font-medium">
                {progressText}
              </p>
            )}

            {problem && (
              <p role="alert" className="text-sm text-destructive">
                {problem}
              </p>
            )}

            <div className="sr-only" role="status" aria-live="polite">
              {announcement}
            </div>
          </div>

          <DialogFooter>
            <Button
              type="button"
              variant="outline"
              disabled={phase === "starting" || phase === "adding" || phase === "cancelling"}
              onClick={handleCancelMerge}
            >
              {t.cancel}
            </Button>
            <Button type="button" disabled={!canMerge} onClick={handleMerge}>
              {t.merge}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <SourcePasswordDialog
        open={passwordPrompt !== null}
        wrong={passwordPrompt?.wrongPassword ?? false}
        description={passwordPrompt ? t.passwordDescription(passwordPrompt.displayName) : undefined}
        confirmLabel={t.passwordConfirm}
        onSubmit={handlePasswordSubmit}
        onCancel={handlePasswordCancel}
      />
    </>
  );
}
