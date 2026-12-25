// Exporting pages as text or PNG files (B2-04, docs/architecture/export.md). The page says what
// to export; the main process asks the user where, in the system's dialogs, and writes the files.
// No file content or path passes through the page.

import { Channel, invoke } from "@tauri-apps/api/core";

import type {
  AnnotationSummaryOutcome,
  DocumentId,
  ExportAnnotationSummaryArgs,
  ExportArgs,
  ExportDone,
  ExportEvent,
  ExportFormDataArgs,
  ExportFormat,
  ExportXfdfArgs,
  FormDataExportOutcome,
  FormDataImportOutcome,
  ImportFormDataArgs,
  ImportXfdfArgs,
  RequestId,
  XfdfImportOutcome,
  XfdfOutcome,
} from "@/ipc/generated/contract";
import { nextRequestId } from "@/ipc/requests";

export type ExportJob = {
  request: RequestId;
  /**
   * What was done once the files are written (how many pages of a Markdown export are scans with
   * no recognised text); null if the user closed a dialog; rejects on failure.
   */
  done: Promise<ExportDone | null>;
};

export type ExportApi = {
  exportPages(
    doc: DocumentId,
    pages: number[],
    format: ExportFormat,
    onProgress: (pagesDone: number, total: number) => void,
  ): ExportJob;
  /** Stops an export before its next page; the pages already written stay. */
  cancel(request: RequestId): Promise<void>;
  /**
   * Writes a summary of the document's annotations as a text or Markdown file (B3-18): the main
   * process makes it and asks where. Without it, the menu item is disabled.
   */
  exportAnnotationSummary?: (args: ExportAnnotationSummaryArgs) => Promise<AnnotationSummaryOutcome>;
  /**
   * Exports the document's annotations into an ISO 19444-1 XFDF file (#446).
   * Without it, the menu item is disabled.
   */
  exportAnnotationsXfdf?: (args: ExportXfdfArgs) => Promise<XfdfOutcome>;
  /**
   * Exports listed non-password form field values as FDF, XFDF, XML, or CSV (B9-05, #905, ADR 0042).
   * Without it, the menu item is disabled.
   */
  exportFormData?: (args: ExportFormDataArgs) => Promise<FormDataExportOutcome>;
  /**
   * Picks and parses an XFDF file for importing annotations into the open document (#447, ADR 0033).
   * Without it, the menu item is disabled.
   */
  pickXfdfImport?: (args: ImportXfdfArgs) => Promise<XfdfImportOutcome>;
  /**
   * Asks for an FDF, XFDF, XML or CSV file and checks its values against the form (B9-05, #905).
   * Nothing is filled in until the import comes back in an `importFormData` edit.
   */
  pickFormDataImport?: (args: ImportFormDataArgs) => Promise<FormDataImportOutcome>;
};

/** What the annotation summary dialog needs (B3-18). */
export type AnnotationSummaryApi = Required<Pick<ExportApi, "exportAnnotationSummary">>;

export const tauriExportApi: ExportApi = {
  exportPages(doc, pages, format, onProgress) {
    const request = nextRequestId();
    const channel = new Channel<ExportEvent>();
    channel.onmessage = (event) => onProgress(event.pagesDone, event.total);
    const args: ExportArgs = { request, doc, pages, format };
    return { request, done: invoke<ExportDone | null>("export_pages", { args, onEvent: channel }) };
  },
  cancel: (request) => invoke<void>("cancel", { request }),
  exportAnnotationSummary: (args) => invoke<AnnotationSummaryOutcome>("export_annotation_summary", { args }),
  exportAnnotationsXfdf: (args) => invoke<XfdfOutcome>("export_annotations_xfdf", { args }),
  exportFormData: (args) => invoke<FormDataExportOutcome>("export_form_data", { args }),
  pickXfdfImport: (args) => invoke<XfdfImportOutcome>("pick_xfdf_import", { args }),
  pickFormDataImport: (args) => invoke<FormDataImportOutcome>("pick_form_data_import", { args }),
};
