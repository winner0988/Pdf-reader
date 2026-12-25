// Fills in form fields with their scripts (#908, ADR 0021): asks the user when it is time to, and
// gives a value to the scripts instead of to the document once they run. Everything goes through
// the queue of field edits, so a value typed later, saving and closing wait for it.

import { useCallback, useEffect, useMemo, useRef, useState, useSyncExternalStore } from "react";

import { until, type FieldEdits } from "@/features/forms/edits";
import { TabFormScripts, withLatest, withScripts, type FormScriptsApi } from "@/features/forms/formScripts";
import { strings } from "@/i18n";
import { ipcErrorCode } from "@/ipc/errors";
import type { DocumentId, Edit, FormField } from "@/ipc/generated/contract";

/** How long no key or mouse button is pressed before the question is shown: it takes the focus from the text box. */
export const QUIET_MS = 500;

type FieldValueEdit = Extract<Edit, { kind: "setFieldValue" }>;

/** What a page's fields tell their scripts. */
export type FieldScripts = {
  /** The field's scripts run, or the user will be asked about them. */
  handles(field: FormField): boolean;
  /** The user typed in the field. */
  typed(field: FormField): void;
  /** The user left the field without changing it. */
  left(field: FormField): void;
  /**
   * Whether `box` lost the focus only to the question about scripts. What is typed in it stays,
   * and it gets the focus back with the answer.
   */
  holds(box: HTMLElement, focused: EventTarget | null): boolean;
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
  /** Makes an edit now (not in the queue); rejects if it could not. */
  apply: (edit: Edit) => Promise<void>;
  showHint: (text: string) => void;
};

/** A script refused the value; the user has been told. */
class RefusedError extends Error {}

/** The keyboard and mouse, to tell when the user is not in the middle of typing. */
class UserInput {
  private last = 0;
  private composing = false;

  readonly whenQuiet = (): Promise<void> =>
    until(() => !this.composing && Date.now() - this.last >= QUIET_MS, Number.POSITIVE_INFINITY);

  listen(): () => void {
    const stop = new AbortController();
    const used = () => {
      this.last = Date.now();
    };
    const composes = (composing: boolean) => () => {
      used();
      this.composing = composing;
    };
    const how = { capture: true, signal: stop.signal };
    for (const kind of ["keydown", "pointerdown", "pointerup"]) window.addEventListener(kind, used, how);
    window.addEventListener("compositionstart", composes(true), how);
    window.addEventListener("compositionend", composes(false), how);
    return () => {
      stop.abort();
      this.composing = false;
    };
  }
}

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

  const [input] = useState(() => new UserInput());
  useEffect(() => input.listen(), [input]);
  const tab = useMemo(() => new TabFormScripts(api ?? NO_SCRIPTS, input.whenQuiet), [api, input]);
  const view = useSyncExternalStore(tab.subscribe, tab.getView);
  useEffect(() => tab.attach(), [tab]);

  // Which scripts the form has is asked when the file is opened, not after every edit.
  const opened = doc !== undefined;
  useEffect(() => {
    if (!opened) return;
    return () => tab.fileOpened();
  }, [tab, opened, session]);
  useEffect(() => {
    const id = now.current.latestDoc();
    if (opened && hasForm && id !== undefined) void tab.load(id);
  }, [tab, opened, session, hasForm]);

  const latestDoc = useCallback(() => (now.current.hasForm ? now.current.latestDoc() : undefined), []);

  /**
   * Values typed when scripts were stopped in a file that needs its password again: they are put
   * in once it is open, which is when the page shows another document than `gone`. The count
   * tells the effect below that there is one more.
   */
  const carried = useRef<{ edit: FieldValueEdit; gone: DocumentId | undefined }[]>([]);
  const [carriedCount, setCarriedCount] = useState(0);

  const apply = useCallback(
    (edit: Edit) =>
      withLatest(
        () => now.current.latestDoc(),
        () => now.current.apply(edit),
      ),
    [],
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
    (edit: FieldValueEdit): Promise<boolean> =>
      edits
        .run(async () => {
          if (!api || !(await tab.ready({ id: edit.field, password: false }, latestDoc))) {
            await now.current.apply(edit);
            return true;
          }
          const answer = await withScripts(latestDoc, (id) =>
            api.runFieldEvent({
              doc: id,
              page: edit.page,
              field: edit.field,
              event: { kind: "commit", value: edit.value },
            }),
          );
          tab.record(answer);
          if (answer.kind === "done") {
            if (!answer.accepted) {
              showHint(strings.forms.scripts.refused);
              throw new RefusedError("a script refused the value");
            }
            return answer.changedFields.some((changed) => changed.field === edit.field);
          }
          // Nothing was put in the document: what the user typed is, without scripts.
          if (answer.kind === "tooManyChanges") showHint(strings.forms.scripts.tooManyChanges);
          try {
            await apply(edit);
          } catch (error) {
            const code = ipcErrorCode(error);
            const gone = now.current.latestDoc() === undefined || code === "unknownDocument" || code === "encrypted";
            if (answer.kind === "tooManyChanges" || !gone) throw error;
            carried.current.push({ edit, gone: now.current.doc });
            setCarriedCount((count) => count + 1);
          }
          return true;
        })
        .catch(failed),
    [api, edits, tab, latestDoc, apply, failed, showHint],
  );

  useEffect(() => {
    if (doc === undefined || recoveryPending) return;
    const values = carried.current.filter(({ gone }) => gone !== doc);
    carried.current = carried.current.filter(({ gone }) => gone === doc);
    for (const { edit } of values) edits.run(() => apply(edit)).catch(failed).catch(() => {});
  }, [carriedCount, doc, recoveryPending, edits, apply, failed]);

  const queued = useRef(false);
  const heldBox = useRef<HTMLElement | null>(null);
  const fieldScripts = useMemo<FieldScripts>(() => {
    const ask = (field: FormField) => {
      if (queued.current || !tab.mayAsk(field)) return;
      queued.current = true;
      void edits
        .run(() => tab.ready(field, latestDoc))
        .finally(() => {
          queued.current = false;
        });
    };
    return {
      handles: (field) => tab.handles(field),
      typed: ask,
      left: ask,
      holds: (box, focused) => {
        if (tab.getView().consent !== "asking") return false;
        // The user went on to another box just before the question took the focus.
        if (focused instanceof Element && !focused.closest('[data-slot="dialog-content"]')) return false;
        heldBox.current = box;
        return true;
      },
    };
  }, [tab, edits, latestDoc]);

  /** Where the focus goes with the answer: `true` leaves it to the dialog. */
  const focusAfter = useCallback(() => {
    const box = heldBox.current;
    heldBox.current = null;
    return box?.isConnected ? box : true;
  }, []);

  return {
    view,
    fieldScripts,
    fill,
    answer: useCallback((run: boolean) => tab.answer(run), [tab]),
    dismissNotice: useCallback(() => tab.dismissNotice(), [tab]),
    focusAfter,
  };
}
