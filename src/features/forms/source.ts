// The form fields of each page, from the main process (B2-09, B7-05, docs/architecture/forms.md).
// Each page is asked for once per document: an edit gives the document a new id, and its pages are
// asked again.

import { invoke } from "@tauri-apps/api/core";

import type { FormScriptsApi } from "@/features/forms/formScripts";
import type { DocumentId, FieldDetection, FormField, FormScriptOutcome, FormScripts, PageFieldProperties } from "@/ipc/generated/contract";

export type FormsApi = {
  getPageFields(doc: DocumentId, pageIndex: number): Promise<FormField[]>;
  getPageFieldProperties?: (doc: DocumentId, pageIndex: number) => Promise<PageFieldProperties>;
  detectFormFields?: (doc: DocumentId, pageIndex: number) => Promise<FieldDetection>;
  /** The form's scripts (#908, ADR 0045); without it none run and none are offered. */
  scripts?: FormScriptsApi;
};

export const tauriFormsApi: FormsApi = {
  getPageFields: (doc, pageIndex) => invoke<FormField[]>("get_page_fields", { doc, pageIndex }),
  getPageFieldProperties: (doc, pageIndex) =>
    invoke<PageFieldProperties>("get_page_field_properties", { doc, pageIndex }),
  detectFormFields: (doc, pageIndex) => invoke<FieldDetection>("detect_form_fields", { doc, pageIndex }),
  scripts: {
    get: (doc) => invoke<FormScripts>("get_form_scripts", { doc }),
    enable: (doc) => invoke<FormScriptOutcome>("enable_form_scripts", { args: { doc } }),
    runFieldEvent: (args) => invoke<FormScriptOutcome>("run_field_event", { args }),
  },
};

export type FormSource = {
  fields(doc: DocumentId, pageIndex: number): Promise<FormField[]>;
  fieldProperties(doc: DocumentId, pageIndex: number): Promise<PageFieldProperties>;
  /** Suggested fields (B9-09); asked for each time, only when the user wants them. */
  detectFields(doc: DocumentId, pageIndex: number): Promise<FieldDetection>;
};

export function createFormSource(api: FormsApi): FormSource {
  let cachedDoc: DocumentId | null = null;
  const pages = new Map<number, Promise<FormField[]>>();
  const editablePages = new Map<number, Promise<PageFieldProperties>>();
  const resetIfDocChanged = (doc: DocumentId) => {
    if (doc !== cachedDoc) {
      cachedDoc = doc;
      pages.clear();
      editablePages.clear();
    }
  };
  return {
    detectFields: (doc, pageIndex) =>
      api.detectFormFields?.(doc, pageIndex) ?? Promise.resolve({ unusable: "notAllowed" }),
    fields(doc, pageIndex) {
      // One document at a time: another one starts an empty cache.
      resetIfDocChanged(doc);
      let answer = pages.get(pageIndex);
      if (!answer) {
        const asked = api.getPageFields(doc, pageIndex);
        answer = asked;
        pages.set(pageIndex, asked);
        // A failure is not remembered: the page asks again the next time it is shown.
        asked.catch(() => {
          if (cachedDoc === doc && pages.get(pageIndex) === asked) pages.delete(pageIndex);
        });
      }
      return answer;
    },
    fieldProperties(doc, pageIndex) {
      if (!api.getPageFieldProperties) {
        return Promise.resolve({ status: "unusable", reason: "notAllowed" });
      }
      resetIfDocChanged(doc);
      let answer = editablePages.get(pageIndex);
      if (!answer) {
        const asked = api.getPageFieldProperties(doc, pageIndex);
        answer = asked;
        editablePages.set(pageIndex, asked);
        asked.catch(() => {
          if (cachedDoc === doc && editablePages.get(pageIndex) === asked) editablePages.delete(pageIndex);
        });
      }
      return answer;
    },
  };
}
