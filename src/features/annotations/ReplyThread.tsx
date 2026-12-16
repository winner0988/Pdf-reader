// Shared reply thread UI (B5-08, ADR 0035): renders replies as strictly plain text with author
// and formatted PdfDate, inline editing for editable replies (Option 4A), reply deletion, and an
// add-reply form at the bottom. Used inside both NoteDialog and AnnotationsListPanel.

import { Pencil, Trash2 } from "lucide-react";
import { useId, useState, type FormEvent } from "react";

import { Button } from "@/components/ui/button";
import { noteText, noteTooLong } from "@/features/annotations/model";
import { formatPdfDate } from "@/features/properties/format";
import { strings } from "@/i18n";
import type { AnnotationId, AnnotationReply } from "@/ipc/generated/contract";

type ReplyThreadProps = {
  replies: readonly AnnotationReply[];
  /** Whether the document author permits annotating (`/P` bit 6) and edits are wired up. */
  allowed: boolean;
  onAddReply?: (text: string) => void;
  onEditReply?: (replyId: AnnotationId, text: string) => void;
  onDeleteReply?: (replyId: AnnotationId) => void;
  /** Compact layout for the sidebar panel; fuller layout inside the dialog. */
  compact?: boolean;
};

export function ReplyThread({
  replies,
  allowed,
  onAddReply,
  onEditReply,
  onDeleteReply,
  compact = false,
}: ReplyThreadProps) {
  const t = strings.annotations.replies;
  const [draft, setDraft] = useState("");
  const [draftProblem, setDraftProblem] = useState<string | null>(null);
  const [editingId, setEditingId] = useState<AnnotationId | null>(null);
  const [editDraft, setEditDraft] = useState("");
  const [editProblem, setEditProblem] = useState<string | null>(null);

  const addInputId = useId();
  const addProblemId = useId();
  const editInputId = useId();
  const editProblemId = useId();

  const handleAddSubmit = (event: FormEvent) => {
    event.preventDefault();
    if (!allowed || !onAddReply) return;
    const cleaned = noteText(draft);
    if (cleaned.trim() === "") {
      setDraftProblem(t.emptyError);
      return;
    }
    if (noteTooLong(cleaned)) {
      setDraftProblem(t.tooLong);
      return;
    }
    setDraft("");
    setDraftProblem(null);
    onAddReply(cleaned);
  };

  const startEdit = (reply: AnnotationReply) => {
    setEditingId(reply.id);
    setEditDraft(reply.text);
    setEditProblem(null);
  };

  const handleEditSubmit = (event: FormEvent, replyId: AnnotationId) => {
    event.preventDefault();
    if (!allowed || !onEditReply) return;
    const cleaned = noteText(editDraft);
    if (cleaned.trim() === "") {
      setEditProblem(t.emptyError);
      return;
    }
    if (noteTooLong(cleaned)) {
      setEditProblem(t.tooLong);
      return;
    }
    setEditingId(null);
    setEditDraft("");
    setEditProblem(null);
    onEditReply(replyId, cleaned);
  };

  return (
    <div
      data-testid="annotation-replies-thread"
      className={compact ? "flex flex-col gap-1.5 border-t pt-2" : "flex flex-col gap-3 border-t pt-3"}
    >
      {replies.length === 0 ? (
        !compact && <p className="text-xs text-muted-foreground">{t.empty}</p>
      ) : (
        <ul aria-label={t.sectionTitle} className="flex flex-col gap-2">
          {replies.map((reply) => {
            const isEditing = editingId === reply.id;
            const dateText = reply.date ? formatPdfDate(reply.date) : null;
            return (
              <li
                key={reply.id}
                data-testid="annotation-reply-item"
                className="rounded-md border border-border/70 bg-muted/30 p-2 text-xs"
              >
                {(reply.author || dateText) && (
                  <div className="mb-1 flex flex-wrap items-center justify-between gap-x-2 text-[11px] text-muted-foreground">
                    {reply.author && <span className="font-medium text-foreground">{reply.author}</span>}
                    {dateText && <span>{dateText}</span>}
                  </div>
                )}

                {isEditing ? (
                  <form
                    onSubmit={(event) => handleEditSubmit(event, reply.id)}
                    className="flex flex-col gap-1.5"
                    noValidate
                  >
                    <label htmlFor={editInputId} className="sr-only">
                      {t.editLabel}
                    </label>
                    <textarea
                      id={editInputId}
                      rows={compact ? 2 : 3}
                      value={editDraft}
                      aria-invalid={editProblem !== null}
                      aria-describedby={editProblem ? editProblemId : undefined}
                      onChange={(event) => {
                        setEditDraft(event.target.value);
                        setEditProblem(null);
                      }}
                      className="w-full resize-y rounded border border-input bg-background px-2 py-1 text-xs text-foreground aria-invalid:border-destructive"
                    />
                    {editProblem && (
                      <p id={editProblemId} role="alert" className="text-[11px] text-destructive">
                        {editProblem}
                      </p>
                    )}
                    <div className="flex justify-end gap-1">
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        className="h-6 px-2 text-xs"
                        onClick={() => {
                          setEditingId(null);
                          setEditProblem(null);
                        }}
                      >
                        {t.cancelEdit}
                      </Button>
                      <Button type="submit" size="sm" className="h-6 px-2 text-xs">
                        {t.saveEdit}
                      </Button>
                    </div>
                  </form>
                ) : (
                  <>
                    <p className="whitespace-pre-wrap break-words text-foreground">{reply.text}</p>
                    {allowed && (onEditReply || onDeleteReply) && (
                      <div className="mt-1.5 flex items-center justify-end gap-1">
                        {onEditReply && reply.editable && (
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            aria-label={t.editReply}
                            title={t.editReply}
                            className="size-6"
                            onClick={() => startEdit(reply)}
                          >
                            <Pencil className="size-3" />
                          </Button>
                        )}
                        {onDeleteReply && (
                          <Button
                            type="button"
                            variant="ghost"
                            size="icon-sm"
                            aria-label={t.deleteReply}
                            title={t.deleteReply}
                            className="size-6"
                            onClick={() => onDeleteReply(reply.id)}
                          >
                            <Trash2 className="size-3" />
                          </Button>
                        )}
                      </div>
                    )}
                  </>
                )}
              </li>
            );
          })}
        </ul>
      )}

      {onAddReply &&
        (allowed ? (
          <form onSubmit={handleAddSubmit} className="flex flex-col gap-1.5" noValidate>
            <label htmlFor={addInputId} className={compact ? "sr-only" : "text-xs font-medium"}>
              {t.inputLabel}
            </label>
            <textarea
              id={addInputId}
              rows={compact ? 2 : 3}
              value={draft}
              placeholder={t.placeholder}
              aria-invalid={draftProblem !== null}
              aria-describedby={draftProblem ? addProblemId : undefined}
              onChange={(event) => {
                setDraft(event.target.value);
                setDraftProblem(null);
              }}
              className="w-full resize-y rounded-md border border-input bg-background px-2 py-1.5 text-xs text-foreground placeholder:text-muted-foreground aria-invalid:border-destructive"
            />
            {draftProblem && (
              <p id={addProblemId} role="alert" className="text-xs text-destructive">
                {draftProblem}
              </p>
            )}
            <div className="flex justify-end">
              <Button type="submit" size="sm" className={compact ? "h-7 px-2.5 text-xs" : undefined}>
                {t.submit}
              </Button>
            </div>
          </form>
        ) : (
          <p className="text-xs text-muted-foreground">{t.cannotReply}</p>
        ))}
    </div>
  );
}
