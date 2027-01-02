import { AlertTriangle, Paperclip, Plus } from "lucide-react";
import { useEffect, useRef, useState } from "react";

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
import { ipcErrorCode } from "@/ipc/errors";
import type { AttachmentInfo, DocumentId, Edit, ErrorCode } from "@/ipc/generated/contract";
import { type AttachmentsApi, tauriAttachmentsApi } from "./api";
import { formatFileSize } from "./size";
import { useAttachments } from "./useAttachments";

/** Attaching files and deleting attachments (B14-01): edits, as those of the pages are. */
export type AttachmentsEditing = {
  /** Whether the author lets the document be changed. */
  allowed: boolean;
  /** Resolves when the edit is made; the document then has a new id. */
  apply: (edit: Edit) => Promise<unknown>;
};

export type AttachmentsPanelProps = {
  doc?: DocumentId;
  isSensitive?: boolean;
  editing?: AttachmentsEditing;
  api?: AttachmentsApi;
};

/** What was done, or why not, and the document it was done to, before it. */
type Notice = { text: string; error: boolean; doc: DocumentId };

const NONE: AttachmentInfo[] = [];

/** Why the attachments were not changed. */
function editFailure(code: ErrorCode): string {
  const errors = strings.attachments.editErrors;
  switch (code) {
    case "tooLarge":
      return errors.tooLarge;
    case "limitExceeded":
      return errors.limitExceeded;
    case "corrupted":
      return errors.corrupted;
    case "unreadable":
      return errors.unreadable;
    case "notAllowed":
      return errors.notAllowed;
    // Repairing the file would take pages or fields away (#958): trying again does not help.
    case "damaged":
      return strings.error.messages.damaged;
    default:
      return errors.other;
  }
}

export function AttachmentsPanel({
  doc,
  isSensitive = false,
  editing,
  api = tauriAttachmentsApi,
}: AttachmentsPanelProps) {
  const state = useAttachments(api, doc);
  const [confirmItem, setConfirmItem] = useState<AttachmentInfo | null>(null);
  const [deleting, setDeleting] = useState<AttachmentInfo | null>(null);
  const [savingId, setSavingId] = useState<number | null>(null);
  const [changing, setChanging] = useState(false);
  const [lastNotice, setNotice] = useState<Notice | null>(null);
  const [docs, setDocs] = useState<{ now?: DocumentId; before?: DocumentId }>({ now: doc });
  if (docs.now !== doc) setDocs({ now: doc, before: docs.now });
  // An edit gives the document a new id. What was said of it is true until the next: an undo.
  const notice = lastNotice && (lastNotice.doc === doc || lastNotice.doc === docs.before) ? lastNotice : null;
  const addButton = useRef<HTMLButtonElement>(null);
  const list = useRef<HTMLUListElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  /** What is being deleted, and its place in the list: what is there afterwards gets the focus. */
  const removed = useRef<{ id: number; at: number } | null>(null);

  const t = strings.attachments;

  const performSave = async (item: AttachmentInfo) => {
    if (doc === undefined) return;
    setSavingId(item.id);
    setNotice(null);
    try {
      const result = await api.saveAttachment(doc, item.id);
      if (result) {
        setNotice(result.marked ? { text: t.saveSuccess, error: false, doc } : { text: t.notMarked, error: true, doc });
      }
    } catch {
      setNotice({ text: t.saveFailed, error: true, doc });
    } finally {
      setSavingId(null);
    }
  };

  const handleSaveClick = (item: AttachmentInfo) => {
    if (item.isDangerous) {
      setConfirmItem(item);
    } else {
      void performSave(item);
    }
  };

  const items = state.status === "ready" ? state.items : NONE;
  // Until the list is that of the document as it is now, its numbers may mean nothing.
  const busy = changing || state.status === "loading" || (state.status === "ready" && state.stale === true);

  useEffect(() => {
    const gone = removed.current;
    if (!gone || busy || items.some((item) => item.id === gone.id)) return;
    removed.current = null;
    // Not when the user went on to something else before the new list was there.
    const focused = document.activeElement;
    if (focused && focused !== document.body && !panel.current?.contains(focused)) return;
    const buttons = list.current?.querySelectorAll<HTMLButtonElement>("[data-delete-attachment]");
    const next = buttons?.[Math.min(gone.at, buttons.length - 1)];
    (next ?? addButton.current)?.focus();
  }, [busy, items]);

  /** Makes an edit; `work` answers with what to say of it, or `null` if nothing was done. */
  const change = async (doc: DocumentId, work: () => Promise<string | null>) => {
    setChanging(true);
    setNotice(null);
    try {
      const done = await work();
      if (done !== null) setNotice({ text: done, error: false, doc });
    } catch (error) {
      removed.current = null;
      setNotice({ text: editFailure(ipcErrorCode(error)), error: true, doc });
    } finally {
      setChanging(false);
    }
  };

  const add = () => {
    if (doc === undefined || !editing?.allowed || busy) return;
    void change(doc, async () => {
      const picked = await api.pickAttachmentFile(doc);
      if (!picked) return null;
      await editing.apply({ kind: "addAttachment", file: picked.file });
      return t.added(picked.name);
    });
  };

  const remove = (item: AttachmentInfo) => {
    if (doc === undefined || !editing?.allowed || busy) return;
    void change(doc, async () => {
      removed.current = { id: item.id, at: items.indexOf(item) };
      await editing.apply({ kind: "deleteAttachment", attachment: item.id });
      return t.deleted(item.name);
    });
  };

  return (
    <div ref={panel} className="flex flex-col gap-3 py-2" data-testid="attachments-panel" aria-busy={busy}>
      <div className="flex min-h-7 items-center justify-between gap-2 px-1">
        <span className="text-xs font-medium text-muted-foreground">
          {items.length > 0 && t.count(items.length)}
        </span>
        {editing?.allowed && (
          <Button
            ref={addButton}
            size="sm"
            variant="outline"
            data-testid="add-attachment-button"
            // Not `disabled`: it would lose the focus while it works.
            aria-disabled={busy}
            onClick={add}
            className="h-7 text-xs aria-disabled:opacity-50"
          >
            <Plus className="size-3.5" aria-hidden="true" />
            {t.add}
          </Button>
        )}
      </div>

      {state.status === "loading" && <p className="px-2 py-2 text-sm text-muted-foreground">{t.loading}</p>}
      {state.status === "failed" && <p className="px-2 py-2 text-sm text-muted-foreground">{t.failed}</p>}
      {state.status === "ready" && items.length === 0 && (
        <p className="px-2 py-2 text-sm text-muted-foreground">{t.empty}</p>
      )}

      {isSensitive && items.length > 0 && (
        <div
          role="alert"
          data-testid="sensitive-warning"
          className="rounded border border-amber-500/40 bg-amber-500/10 p-2 text-xs text-amber-800 dark:text-amber-200"
        >
          {t.sensitiveWarning}
        </div>
      )}

      {notice && (
        <div
          role="status"
          data-testid="attachments-notice"
          className={`rounded border p-2 text-xs ${
            notice.error
              ? "border-destructive/40 bg-destructive/10 text-destructive"
              : "border-primary/40 bg-primary/10 text-primary"
          }`}
        >
          {notice.text}
        </div>
      )}

      {items.length > 0 && (
        <ul ref={list} className="flex flex-col gap-2" role="list">
          {items.map((item) => {
            const isSaving = savingId === item.id;
            const extDisplay = item.extension || t.noExtension;
            const sizeText = item.size !== null ? t.claimedSize(formatFileSize(item.size)) : t.unknownSize;
            const sourceText =
              item.source.type === "document" ? t.sourceDocument : t.sourcePage(item.source.page + 1);

            return (
              <li
                key={item.id}
                data-testid="attachment-item"
                className="flex flex-col gap-1.5 rounded-lg border bg-card p-2.5 text-card-foreground shadow-sm"
              >
                <div className="flex items-start justify-between gap-2">
                  <div className="flex min-w-0 items-start gap-1.5">
                    <Paperclip className="mt-0.5 h-4 w-4 shrink-0 text-muted-foreground" aria-hidden="true" />
                    <div className="min-w-0">
                      <p className="break-all text-xs font-medium leading-snug" title={item.name}>
                        {item.name}
                      </p>
                      <div className="mt-1 flex flex-wrap items-center gap-1.5">
                        <span
                          data-testid="attachment-extension"
                          className="rounded bg-muted px-1.5 py-0.5 font-mono text-[11px] text-muted-foreground"
                        >
                          {extDisplay}
                        </span>
                        <span className="text-[11px] text-muted-foreground">{sourceText}</span>
                        <span className="text-[11px] text-muted-foreground">·</span>
                        <span className="text-[11px] text-muted-foreground">{sizeText}</span>
                      </div>
                    </div>
                  </div>
                </div>

                {item.description && (
                  <p className="line-clamp-2 text-xs text-muted-foreground" title={item.description}>
                    {item.description}
                  </p>
                )}

                {item.isDangerous && (
                  <div
                    data-testid="attachment-dangerous"
                    className="flex items-center gap-1 text-[11px] font-medium text-destructive"
                  >
                    <AlertTriangle className="h-3.5 w-3.5 shrink-0" aria-hidden="true" />
                    <span>{t.dangerousWarning}</span>
                  </div>
                )}

                <div className="mt-1 flex justify-end gap-1.5">
                  {editing?.allowed && (
                    <Button
                      size="sm"
                      variant="ghost"
                      data-delete-attachment
                      data-testid="delete-attachment-button"
                      aria-disabled={busy}
                      aria-label={t.deleteLabel(item.name)}
                      onClick={() => !busy && setDeleting(item)}
                      className="h-7 text-xs text-destructive hover:text-destructive aria-disabled:opacity-50"
                    >
                      {t.delete}
                    </Button>
                  )}
                  <Button
                    size="sm"
                    variant="outline"
                    data-testid="save-attachment-button"
                    disabled={isSaving}
                    onClick={() => handleSaveClick(item)}
                    className="h-7 text-xs"
                  >
                    {isSaving ? t.saving : t.save}
                  </Button>
                </div>
              </li>
            );
          })}
        </ul>
      )}

      {deleting && (
        <Dialog open={true} onOpenChange={(open) => !open && setDeleting(null)}>
          <DialogContent data-testid="delete-attachment-dialog">
            <DialogHeader>
              <DialogTitle>{t.deleteConfirm.title}</DialogTitle>
              <DialogDescription className="break-words">
                {t.deleteConfirm.message(deleting.name)}
              </DialogDescription>
            </DialogHeader>
            {deleting.annotations > 0 && (
              <p className="text-sm text-muted-foreground">{t.deleteConfirm.onPages(deleting.annotations)}</p>
            )}
            {deleting.staysInFile && (
              <p
                data-testid="delete-attachment-stays"
                className="rounded border border-amber-500/40 bg-amber-500/10 p-2 text-sm text-amber-800 dark:text-amber-200"
              >
                {t.deleteConfirm.stays}
              </p>
            )}
            <DialogFooter className="gap-2 sm:gap-0">
              <Button variant="outline" onClick={() => setDeleting(null)}>
                {t.deleteConfirm.cancel}
              </Button>
              <Button
                variant="destructive"
                data-testid="delete-attachment-confirm"
                onClick={() => {
                  const target = deleting;
                  setDeleting(null);
                  remove(target);
                }}
              >
                {t.deleteConfirm.confirm}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}

      {confirmItem && (
        <Dialog open={true} onOpenChange={(open) => !open && setConfirmItem(null)}>
          <DialogContent data-testid="danger-confirm-dialog">
            <DialogHeader>
              <DialogTitle>{t.dangerConfirm.title}</DialogTitle>
              <DialogDescription>
                {t.dangerConfirm.message(confirmItem.extension || t.noExtension)}
              </DialogDescription>
            </DialogHeader>
            <DialogFooter className="gap-2 sm:gap-0">
              <Button
                variant="outline"
                data-testid="danger-cancel-button"
                onClick={() => setConfirmItem(null)}
              >
                {t.dangerConfirm.cancel}
              </Button>
              <Button
                variant="destructive"
                data-testid="danger-confirm-button"
                onClick={() => {
                  const target = confirmItem;
                  setConfirmItem(null);
                  void performSave(target);
                }}
              >
                {t.dangerConfirm.confirm}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
