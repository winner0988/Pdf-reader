// Whether the scripts of a form's fields may run in this tab (#908, ADR 0021): nothing runs when
// a document opens; the user is asked once, the first time they type in or leave a field that has
// scripts, and the answer lasts as long as the tab. Nothing is remembered.

import { until } from "@/features/forms/edits";
import { ipcErrorCode } from "@/ipc/errors";
import type {
  BlockedScriptAction,
  DocumentId,
  FieldEventArgs,
  FormField,
  FormScriptOutcome,
  FormScripts,
} from "@/ipc/generated/contract";

/** What a script asked the app to do outside the form, in the order the banner names it. */
export const BLOCKED_SCRIPT_ACTIONS = [
  "alert",
  "print",
  "launchUrl",
  "mailDocument",
  "submitForm",
  "menuCommand",
] as const satisfies readonly BlockedScriptAction[];

// Compile-time check: every kind the contract knows is named.
type Assert<T extends true> = T;
export type AllBlockedActionsListed = Assert<
  [Exclude<BlockedScriptAction, (typeof BLOCKED_SCRIPT_ACTIONS)[number]>] extends [never] ? true : false
>;

export type FormScriptsApi = {
  /** What scripts the form has; runs nothing. */
  get(doc: DocumentId): Promise<FormScripts>;
  /** Turns scripts on; only called once the user agreed. */
  enable(doc: DocumentId): Promise<FormScriptOutcome>;
  runFieldEvent(args: FieldEventArgs): Promise<FormScriptOutcome>;
};

/** `tooLarge`: the document's scripts are over 1 MB together, so they are neither offered nor run. */
export type FormScriptAvailability = "none" | "available" | "tooLarge";

export type FormScriptConsent =
  | "unasked"
  | "asking"
  /** The user agreed; the worker is turning scripts on. */
  | "enabling"
  | "running"
  | "declined"
  /** Off for good in this tab: they ran too long, are too large, or could not (go on to) run. */
  | "stopped";

export type FormScriptNotice = "tooLarge" | "timedOut" | "failed";

export type FormScriptsView = {
  availability: FormScriptAvailability;
  consent: FormScriptConsent;
  notice: FormScriptNotice | null;
  /** Each kind once, in the order of `BLOCKED_SCRIPT_ACTIONS`. */
  blocked: readonly BlockedScriptAction[];
};

/** How long to wait for the id that replaces one the main process no longer knows. */
const REPLACED_TIMEOUT_MS = 1000;

export type LatestDoc = () => DocumentId | undefined;

/**
 * Calls `work` with the document's id; once more with its new one if an undo, say, replaced it
 * on the way: the main process did nothing for an id it does not know.
 */
export async function withLatest<T>(
  latestDoc: LatestDoc,
  work: (doc: DocumentId) => Promise<T>,
): Promise<{ doc: DocumentId; answer: T }> {
  const before = latestDoc();
  if (before === undefined) throw new Error("no document");
  try {
    return { doc: before, answer: await work(before) };
  } catch (error) {
    if (ipcErrorCode(error) !== "unknownDocument") throw error;
    await until(() => latestDoc() !== before, REPLACED_TIMEOUT_MS);
    const after = latestDoc();
    if (after === undefined || after === before) throw error;
    return { doc: after, answer: await work(after) };
  }
}

/** Runs scripts, and waits until the document that their changes made is the latest one. */
export async function withScripts(
  latestDoc: LatestDoc,
  run: (doc: DocumentId) => Promise<FormScriptOutcome>,
): Promise<FormScriptOutcome> {
  const { doc, answer } = await withLatest(latestDoc, run);
  if (answer.kind === "done" && answer.changedFields.length > 0) await until(() => latestDoc() !== doc);
  return answer;
}

type AskingField = Pick<FormField, "id" | "password">;

/**
 * Whether typing in or leaving `field` is a reason to ask. ADR 0021: only a field that has
 * scripts itself. `scripts.calculates` says that other fields can start a calculation too.
 * A password never reaches the document.
 */
export function fieldAsksForScripts(field: AskingField, scripts: Pick<FormScripts, "fields" | "calculates">): boolean {
  return !field.password && scripts.fields.includes(field.id);
}

/**
 * The consent of one tab, which shows one file: it outlives the document's ids, and the file
 * being opened again when its password was needed.
 */
export class TabFormScripts {
  private view: FormScriptsView = { availability: "none", consent: "unasked", notice: null, blocked: [] };
  private readonly listeners = new Set<() => void>();
  /** Those waiting for the user's answer, and for scripts to be on. */
  private waiting: ((running: boolean) => void)[] = [];
  private latestDoc: LatestDoc = () => undefined;
  private found: FormScripts | null = null;
  private loading: Promise<void> | null = null;
  /** Counts the documents opened in the tab, so that an answer about an earlier one is dropped. */
  private opened = 0;
  private closed = false;
  private readonly api: Pick<FormScriptsApi, "get" | "enable">;
  private readonly whenQuiet: () => Promise<void>;

  /** `whenQuiet` resolves once the user is not in the middle of typing. */
  constructor(api: Pick<FormScriptsApi, "get" | "enable">, whenQuiet: () => Promise<void> = () => Promise.resolve()) {
    this.api = api;
    this.whenQuiet = whenQuiet;
  }

  readonly getView = (): FormScriptsView => this.view;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  /** The tab is there; the returned function says that it is not any more, and frees who waits. */
  attach(): () => void {
    this.closed = false;
    return () => {
      this.closed = true;
      this.withdraw();
    };
  }

  private update(change: Partial<FormScriptsView>) {
    this.view = { ...this.view, ...change };
    for (const listener of this.listeners) listener();
  }

  /** The tab's file was opened (again): what was found in it before no longer counts. */
  fileOpened() {
    this.opened += 1;
    this.found = null;
    this.loading = null;
    this.withdraw();
    // A file opened again has its scripts off.
    if (this.view.consent === "running") this.stop("failed");
    this.update({ availability: "none" });
  }

  /** Asks which scripts the document has: once, and again only if that failed. */
  load(doc: DocumentId): Promise<void> {
    if (this.loading) return this.loading;
    const opened = this.opened;
    const loading = this.api.get(doc).then(
      (found) => {
        if (opened !== this.opened) return;
        this.found = found;
        if (found.state === "tooLarge") {
          this.update({ availability: "tooLarge" });
          this.stop("tooLarge");
        } else if (found.state === "off" || found.state === "on") {
          this.update({ availability: "available" });
          // The page was loaded again after the user had agreed.
          if (found.state === "on" && this.view.consent === "unasked") this.update({ consent: "running" });
        }
      },
      () => {
        if (opened === this.opened) this.loading = null;
      },
    );
    this.loading = loading;
    return loading;
  }

  /** Whether the user could be asked because of `field`, as far as is known now. */
  mayAsk(field: AskingField): boolean {
    if (this.closed || this.view.consent !== "unasked") return false;
    if (this.found === null) return this.loading !== null;
    return this.view.availability === "available" && fieldAsksForScripts(field, this.found);
  }

  /** Whether `field` has scripts that run, or that the user will be asked about. */
  handles(field: AskingField): boolean {
    if (this.found === null || !fieldAsksForScripts(field, this.found)) return false;
    return this.view.consent === "running" || this.mayAsk(field);
  }

  /**
   * Resolves to whether scripts run, asking the user first if `field` is a reason to and they
   * were never asked. `latestDoc` is asked again when the user answers: an undo may have given
   * the document another id by then.
   */
  async ready(field: AskingField, latestDoc: LatestDoc): Promise<boolean> {
    const doc = latestDoc();
    if (doc === undefined || this.closed) return false;
    await this.load(doc);
    if (this.view.consent === "unasked") {
      if (!this.mayAsk(field)) return false;
      const opened = this.opened;
      await this.whenQuiet();
      if (this.closed || opened !== this.opened) return false;
    }
    // Asked anew: the answer may have come while this waited.
    const { consent } = this.view;
    if (consent === "running") return true;
    if (consent === "declined" || consent === "stopped") return false;
    const answered = new Promise<boolean>((resolve) => this.waiting.push(resolve));
    if (consent === "unasked") {
      this.latestDoc = latestDoc;
      this.update({ consent: "asking" });
    }
    return answered;
  }

  /** The user's answer. Only the first one counts. */
  answer(run: boolean) {
    if (this.view.consent !== "asking") return;
    if (!run) {
      this.update({ consent: "declined" });
      this.release(false);
      return;
    }
    if (this.latestDoc() === undefined) {
      this.withdraw();
      return;
    }
    this.update({ consent: "enabling" });
    withScripts(this.latestDoc, (doc) => this.api.enable(doc)).then(
      (outcome) => {
        // The document was closed or opened again in the meantime.
        if (this.view.consent !== "enabling") return;
        this.record(outcome);
        if (this.view.consent !== "enabling") return;
        this.update({ consent: "running" });
        this.release(true);
      },
      () => {
        if (this.view.consent === "enabling") this.stop("failed");
      },
    );
  }

  /** Takes in how scripts ended: what they were kept from doing, and whether they are off now. */
  record(outcome: FormScriptOutcome) {
    if (outcome.kind === "stopped") {
      this.stop(outcome.reason === "timeout" ? "timedOut" : "failed");
      return;
    }
    if (outcome.kind === "notEnabled") {
      // The worker ended for another reason, and its scripts with it.
      this.stop("failed");
      return;
    }
    const blocked = BLOCKED_SCRIPT_ACTIONS.filter(
      (action) => this.view.blocked.includes(action) || outcome.blockedActions.includes(action),
    );
    if (blocked.length !== this.view.blocked.length) this.update({ blocked });
  }

  dismissNotice() {
    this.update({ notice: null });
  }

  /** Takes back a question nobody answered, and stops scripts that were just being turned on. */
  private withdraw() {
    if (this.view.consent === "asking") this.update({ consent: "unasked" });
    if (this.view.consent === "enabling") this.stop("failed");
    this.release(false);
  }

  private stop(notice: FormScriptNotice) {
    this.update({ consent: "stopped", notice });
    this.release(false);
  }

  private release(running: boolean) {
    const waiting = this.waiting;
    this.waiting = [];
    for (const resolve of waiting) resolve(running);
  }
}
