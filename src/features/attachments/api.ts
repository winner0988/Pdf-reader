import { invoke } from "@tauri-apps/api/core";
import type {
  AttachmentFile,
  AttachmentId,
  AttachmentInfo,
  DocumentId,
  SaveAttachmentResult,
} from "@/ipc/generated/contract";

export type AttachmentsApi = {
  getAttachments(doc: DocumentId): Promise<AttachmentInfo[]>;
  saveAttachment(doc: DocumentId, attachment: AttachmentId): Promise<SaveAttachmentResult | null>;
  /** Asks for a file to attach (B14-01), which the edit then names. `null` when nothing was chosen. */
  pickAttachmentFile(doc: DocumentId): Promise<AttachmentFile | null>;
};

export const tauriAttachmentsApi: AttachmentsApi = {
  getAttachments: (doc) => invoke<AttachmentInfo[]>("get_attachments", { doc }),
  saveAttachment: (doc, attachment) => invoke<SaveAttachmentResult | null>("save_attachment", { doc, attachment }),
  pickAttachmentFile: (doc) => invoke<AttachmentFile | null>("pick_attachment_file", { doc }),
};
