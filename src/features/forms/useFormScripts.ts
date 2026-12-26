// Fills in form fields with their scripts (#908, ADR 0021, ADR 0045): a value goes to the scripts
// instead of to the document while the user has them on. Everything goes through the queue of field
// edits, so that later values, saving and closing wait for it.

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import type { FieldEdits } from "@/features/forms/edits";
import { TabFormScripts, withLatest, withScripts, type FormScriptsApi } from "@/features/forms/formScripts";
import { strings } from "@/i18n";
import { ipcErrorCode } from "@/ipc/errors";
import type { DocumentId, Edit, FormField } from "@/ipc/generated/contract";

type FieldValueEdit = Extract<Edit, { kind: "setFieldValue" }>;

/** What a page's fields tell, and ask, about their scripts. */
export type FieldScripts = {
  /** The field's scripts run, or would if the user turned them on. */
  handles(field: FormField): boolean;
  /** The user changed what is in the field, or what is chosen. */
  changed(field: FormField): void;
  /**
   * The tab's file is closed, though the user did not close it: its worker ended, and the file
   * needs its password again. What is being typed is to be sent now; it is kept for the file.
   */
  fileGone(): boolean;
};

type Options = {
  api: FormScriptsApi | undefined;
  /** The document shown now, if one is; `session` changes when the file is opened again. */
  doc: DocumentId | undefined;
  session: number | undefined;
  /** The document has a form that may be filled in. */
  hasForm: boolean;
  /** Changes of an earlier run are offered: nothing is put in the document before the answer. */
  recoveryPending: boolean;
  edits: FieldEdits;
  /** The document as the main process last described it. */
  latestDoc: () => DocumentId | undefined;
  /** The main process has closed the file, even if the page still shows it. */
  fileClosed: () => boolean;
  /** Makes an edit now (not in the queue); rejects if it could not. */
  apply: (edit: Edit) => Promise<void>;
  showHint: (text: string) => void;
};

/** A script refused the value; the user has been told. */
class RefusedError extends Error {}

const NO_SCRIPTS: Pick<FormScriptsApi, "get" | "enable"> = {
  get: () => Promise.resolve({ state: "none", fields: [], calculates: false }),
  enable: () => Promise.resolve({ kind: "notEnabled" }),
};

export function useFormScripts(options: Options) {
  const { api, doc, session, hasForm, recoveryPending, edits, showHint } = options;
  // What the queue calls later must see the document as it is then.
  const now = useRef(options);
  useEffect(() => {
    now.current = options;
  });
  const latestDoc = useCallback(() => now.current.latestDoc(), []);

  const tab = useMemo(() => new TabFormScripts(api ?? NO_SCRIPTS), [api]);
  const view = useSyncExternalStore(tab.subscribe, tab.getView);

  // Which scripts the form has is asked when the file is opened, not after every edit.
  const opened = doc !== undefined;
  useEffect(() => {
    if (!opened) return;
    return () => tab.fileClosed();
  }, [tab, opened, session]);
  useEffect(() => {
    const id = latestDoc();
    if (opened && hasForm && id !== undefined) void tab.load(id);
  }, [tab, opened, session, hasForm, latestDoc]);

  /**
   * Values typed when the worker ended with the scripts, in a file that needs its password again:
   * they are put in once it is open, which is when the page shows another document than `gone`. The count
   * tells the effect below that there is one more, and the user that they are not in the file yet.
   */
  const carried = useRef<{ edit: FieldValueEdit; gone: DocumentId | undefined }[]>([]);
  const [carriedCount, setCarriedCount] = useState(0);

  const apply = useCallback(
    (edit: Edit) => withLatest(latestDoc, () => now.current.apply(edit)),
    [latestDoc],
  );

  const failed = useCallback(
    (error: unknown): never => {
      if (!(error instanceof RefusedError)) {
        showHint(ipcErrorCode(error) === "limitExceeded" ? strings.pages.saveFirst : strings.forms.failed);
      }
      throw error;
    },
    [showHint],
  );

  /** Resolves to whether the document has another value for the field than before. */
  const fill = useCallback(
    (edit: FieldValueEdit): Promise<boolean> => {
      // As it is when the user leaves the field: turning the scripts on or off is for later values.
      const { status } = tab.getView();
      const useScripts = status === "on" || status === "enabling";
      return edits
        .run(async () => {
          const ended = () => tab.getView().status === "stopped";
          if (!api || (!useScripts && !ended())) {
            await now.current.apply(edit);
            return true;
          }
          // Stopped, or the file closed, since the user left the field: the value goes in alone.
          // So it does when the call fails: the worker may have ended for another reason. Putting
          // the same value in once more changes nothing if it had arrived.
          let callFailed = false;
          const answer =
            ended() || latestDoc() === undefined
              ? null
              : await withScripts(latestDoc, (id) =>
                  api.runFieldEvent({
                    doc: id,
                    page: edit.page,
                    field: edit.field,
                    event: { kind: "commit", value: edit.value },
                  }),
                ).catch(() => {
                  callFailed = true;
                  return null;
                });
          if (answer) tab.record(answer);
          if (answer?.kind === "done") {
            if (!answer.accepted) {
              showHint(strings.forms.scripts.refused);
              throw new RefusedError("a script refused the value");
            }
            return answer.changedFields.some((changed) => changed.field === edit.field);
          }
          // Nothing was put in the document: what the user typed is, without scripts.
          if (answer?.kind === "tooManyChanges") showHint(strings.forms.scripts.tooManyChanges);
          try {
            await apply(edit);
          } catch (error) {
            const code = ipcErrorCode(error);
            const gone = latestDoc() === undefined || code === "unknownDocument" || code === "encrypted";
            if (answer?.kind === "tooManyChanges" || !gone) throw error;
            carried.current.push({ edit, gone: now.current.doc });
            setCarriedCount((count) => count + 1);
          }
          if (callFailed) tab.notRun();
          return true;
        })
        .catch(failed);
    },
    [api, edits, tab, latestDoc, apply, failed, showHint],
  );

  useEffect(() => {
    if (doc === undefined || recoveryPending) return;
    const values = carried.current.filter(({ gone }) => gone !== doc);
    carried.current = carried.current.filter(({ gone }) => gone === doc);
    for (const { edit } of values) {
      edits
        .run(() => apply(edit))
        .catch(failed)
        .catch(() => {})
        .finally(() => setCarriedCount((count) => count - 1));
    }
  }, [carriedCount, doc, recoveryPending, edits, apply, failed]);

  const fieldScripts = useMemo<FieldScripts>(
    () => ({
      handles: (field) => tab.handles(field),
      changed: (field) => {
        // Asks again if the main process could not say before.
        const id = latestDoc();
        if (id !== undefined) void tab.load(id);
        tab.changed(field);
      },
      fileGone: () => {
        const { status } = tab.getView();
        return status !== "off" && now.current.fileClosed();
      },
    }),
    [tab, latestDoc],
  );

  return {
    view,
    /** Values wait for the file to be open again; they are lost if its tab is closed first. */
    valuesWaiting: carriedCount > 0,
    fieldScripts,
    fill,
    turnOn: useCallback(() => void tab.turnOn(latestDoc, (work) => edits.run(work)), [tab, latestDoc, edits]),
    turnOff: useCallback(() => tab.turnOff(), [tab]),
    dismissNotice: useCallback(() => tab.dismissNotice(), [tab]),
  };
}
