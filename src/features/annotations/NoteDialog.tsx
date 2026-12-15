// What a note says and its reply thread (B2-07, B5-08, ADR 0035): typed for a new note, changed
// for an existing note alongside its replies, or opened for the reply thread of any annotation.

import { useEffect, useId, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { annotationLabel, noteText, noteTooLong } from "@/features/annotations/model";
import { ReplyThread } from "@/features/annotations/ReplyThread";
import type { AnnotationSource } from "@/features/annotations/source";
import { formatPdfDate } from "@/features/properties/format";
import { strings } from "@/i18n";
import type { AnnotationId, DocumentId, PageAnnotation } from "@/ipc/generated/contract";

type NoteDialogProps = {
  /** A new note (`null`), or what an existing note says. */
  initial: string | null;
  /** When viewing/editing an existing annotation, carries its metadata and reply thread (B5-08). */
  annotation?: PageAnnotation;
  /** `"replies"` shows only the annotation header + reply thread (for highlights, shapes, etc.). */
  mode?: "add" | "edit" | "replies";
  /** Optional live source + doc + page so reply edits refresh the thread while the dialog stays open. */
  doc?: DocumentId;
  page?: number;
  source?: AnnotationSource;
  /** Whether the document author permits annotating (`/P` bit 6). Defaults to true for legacy callers. */
  allowed?: boolean;
  onSave: (text: string) => void;
  onAddReply?: (text: string) => void;
  onEditReply?: (replyId: AnnotationId, text: string) => void;
  onDeleteReply?: (replyId: AnnotationId) => void;
  onCancel: () => void;
};

/** Shown while it is mounted: the shell mounts it for one note/thread and unmounts it when done. */
export function NoteDialog({
  initial,
  annotation,
  mode = initial === null ? "add" : "edit",
  doc,
  page,
  source,
  allowed = true,
  onSave,
  onAddReply,
  onEditReply,
  onDeleteReply,
  onCancel,
}: NoteDialogProps) {
  const t = strings.annotations.noteDialog;
  const rt = strings.annotations.replies;
  const [text, setText] = useState(initial ?? "");
  const [problem, setProblem] = useState<string | null>(null);
  const [fetched, setFetched] = useState<{ doc: DocumentId; annotation: PageAnnotation } | null>(null);
  const fieldId = useId();
  const problemId = useId();

  useEffect(() => {
    if (!source || doc === undefined || page === undefined || !annotation) return;
    let current = true;
    void source.annotations(doc, page).then(
      (list) => {
        if (!current) return;
        const found = list.find((item) => item.id === annotation.id);
        if (found) setFetched({ doc, annotation: found });
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, [source, doc, page, annotation]);

  const activeAnnotation =
    fetched && fetched.doc === doc && annotation && fetched.annotation.id === annotation.id
      ? fetched.annotation
      : annotation;
  const parentDate = activeAnnotation?.date ? formatPdfDate(activeAnnotation.date) : null;

  const submit = (event: FormEvent) => {
    event.preventDefault();
    const cleaned = noteText(text);
    if (cleaned.trim() === "") setProblem(t.empty);
    else if (noteTooLong(cleaned)) setProblem(t.tooLong);
    else onSave(cleaned);
  };

  const title =
    mode === "add" ? t.addTitle : mode === "replies" ? rt.dialogTitle : t.editTitle;

  return (
    <Dialog open onOpenChange={(open) => !open && onCancel()}>
      <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
        </DialogHeader>

        {activeAnnotation && (activeAnnotation.author || parentDate || mode === "replies") && (
          <div className="space-y-1 rounded-md border bg-muted/30 p-2 text-xs">
            {mode === "replies" && (
              <p className="font-medium text-foreground">{annotationLabel(activeAnnotation)}</p>
            )}
            {(activeAnnotation.author || parentDate) && (
              <div className="flex flex-wrap items-center justify-between gap-x-2 text-[11px] text-muted-foreground">
                {activeAnnotation.author && (
                  <span className="font-medium text-foreground">{activeAnnotation.author}</span>
                )}
                {parentDate && <span>{parentDate}</span>}
              </div>
            )}
          </div>
        )}

        {mode !== "replies" &&
          (allowed || mode === "add" ? (
            <form onSubmit={submit} className="grid gap-4" noValidate>
              <div className="grid gap-2 text-sm">
                <label htmlFor={fieldId} className="font-medium">
                  {t.label}
                </label>
                <textarea
                  id={fieldId}
                  autoFocus
                  rows={5}
                  value={text}
                  aria-invalid={problem !== null}
                  aria-describedby={problem ? problemId : undefined}
                  onChange={(event) => {
                    setText(event.target.value);
                    setProblem(null);
                  }}
                  className="min-h-24 resize-y rounded-md border bg-background px-2 py-1.5 aria-invalid:border-destructive"
                />
                {problem && (
                  <p id={problemId} role="alert" className="text-destructive">
                    {problem}
                  </p>
                )}
              </div>
              <DialogFooter>
                <Button type="button" variant="outline" onClick={onCancel}>
                  {t.cancel}
                </Button>
                <Button type="submit">{t.save}</Button>
              </DialogFooter>
            </form>
          ) : (
            <div className="space-y-2 text-sm">
              <p className="whitespace-pre-wrap break-words rounded-md border bg-muted/20 px-2.5 py-2">
                {activeAnnotation?.text ?? initial ?? ""}
              </p>
            </div>
          ))}

        {mode !== "add" && activeAnnotation && (
          <div className="space-y-2">
            <h3 className="text-xs font-medium text-muted-foreground">
              {rt.sectionTitle}
              {(activeAnnotation.replies?.length ?? 0) > 0
                ? ` (${activeAnnotation.replies?.length ?? 0})`
                : ""}
            </h3>
            <ReplyThread
              replies={activeAnnotation.replies ?? []}
              allowed={allowed}
              onAddReply={onAddReply}
              onEditReply={onEditReply}
              onDeleteReply={onDeleteReply}
            />
          </div>
        )}

        {(mode === "replies" || (!allowed && mode === "edit")) && (
          <DialogFooter>
            <Button type="button" variant="outline" onClick={onCancel}>
              {t.cancel}
            </Button>
          </DialogFooter>
        )}
      </DialogContent>
    </Dialog>
  );
}
