// Making a PDF (docs/architecture/create-pdf.md): of files (B3-03), of blank pages or of what was
// copied (B10-02). The page only asks: the main process shows the system's dialogs for the files
// and for where the PDF goes, reads the clipboard, has a sandboxed worker make the PDF, and opens
// it in a tab. No path, file content or clipboard content passes through the page.

import { invoke } from "@tauri-apps/api/core";

import type { BlankDocument, CreatePdfArgs, CreateResult } from "@/ipc/generated/contract";

export type CreateApi = {
  /**
   * Asks which files, then where the PDF goes, and makes it. `null` if the user closed either
   * dialog, or a PDF is being made already; rejects if the PDF could not be made.
   */
  createPdf(): Promise<CreateResult | null>;
  /** The same for a document of blank pages: asks only where it goes. */
  createBlankPdf(document: BlankDocument): Promise<CreateResult | null>;
  /**
   * The same for the picture or the text on the clipboard, which the main process reads now, once.
   * Rejects before it asks where the PDF goes when there is neither.
   */
  createPdfFromClipboard(): Promise<CreateResult | null>;
};

const create = (args: CreatePdfArgs) => invoke<CreateResult | null>("create_pdf", { args });

export const tauriCreateApi: CreateApi = {
  createPdf: () => create({ from: "files" }),
  createBlankPdf: (document) => create({ from: "blank", document }),
  createPdfFromClipboard: () => create({ from: "clipboard" }),
};
