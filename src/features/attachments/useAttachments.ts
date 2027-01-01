import { useEffect, useState } from "react";
import type { AttachmentInfo, DocumentId } from "@/ipc/generated/contract";
import type { AttachmentsApi } from "./api";

export type AttachmentsState =
  | { status: "loading" }
  | { status: "failed" }
  /** `stale`: those the document had before an edit, until the new list is there. */
  | { status: "ready"; items: AttachmentInfo[]; stale?: boolean };

/**
 * Loads the attachments of `doc`; answers for other documents are ignored. An edit gives the
 * document a new id: the list stays as it was until the new one is there, so that the place in it
 * and the focus are kept.
 */
export function useAttachments(api: AttachmentsApi, doc: DocumentId | undefined): AttachmentsState {
  const [loaded, setLoaded] = useState<{ doc: DocumentId; state: AttachmentsState } | null>(null);

  useEffect(() => {
    if (doc === undefined) return;
    let current = true;
    api.getAttachments(doc).then(
      (items) => {
        if (current) setLoaded({ doc, state: { status: "ready", items } });
      },
      () => {
        if (current) setLoaded({ doc, state: { status: "failed" } });
      },
    );
    return () => {
      current = false;
    };
  }, [api, doc]);

  if (doc === undefined) return { status: "ready", items: [] };
  if (loaded === null) return { status: "loading" };
  if (loaded.doc === doc) return loaded.state;
  return loaded.state.status === "ready" ? { ...loaded.state, stale: true } : { status: "loading" };
}
