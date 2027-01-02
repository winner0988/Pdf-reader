// Whether the scripts of a form's fields run in this tab (#908, ADR 0021, ADR 0045): nothing runs
// when a document opens. A bar offers to turn them on at the first change of a field that they
// may act on; the user can do so, and turn them off again, as long as the tab is open. Nothing is
// remembered.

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
  /** Turns scripts on; only called when the user asked for it. */
  enable(doc: DocumentId): Promise<FormScriptOutcome>;
  runFieldEvent(args: FieldEventArgs): Promise<FormScriptOutcome>;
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

/**
 * How a call that runs scripts ended. `damaged`: none ran, because the file is damaged. The main
 * process opens the file again without them, as after `stopped`.
 */
export type ScriptsOutcome = FormScriptOutcome | { kind: "damaged" };

/** Runs scripts, and waits until the document that their changes made is the latest one. */
export async function withScripts(
  latestDoc: LatestDoc,
  run: (doc: DocumentId) => Promise<FormScriptOutcome>,
): Promise<ScriptsOutcome> {
  try {
    const { doc, answer } = await withLatest(latestDoc, run);
    if (answer.kind === "done" && answer.changedFields.length > 0) await until(() => latestDoc() !== doc);
    return answer;
  } catch (error) {
    if (ipcErrorCode(error) === "corrupted") return { kind: "damaged" };
    throw error;
  }
}

/**
 * What the form's scripts are for, which decides when they are offered and how: `calculates`
 * when some field is calculated from others, `formats` when they only check or format fields.
 */
export type FormScriptsKind = "calculates" | "formats";

/** `stopped`: they cannot be turned on (again) in this tab. */
export type FormScriptsStatus = "off" | "enabling" | "on" | "stopped";

export type FormScriptNotice =
  /** Over 1 MB together. */
  | "tooLarge"
  | "timedOut"
  /** The worker ended while they ran. */
  | "crashed"
  /** The file is damaged. */
  | "damaged"
  /** Stopped earlier in this tab, for a reason the page was not told. */
  | "stopped"
  /** They could not be turned on; the user may try again. */
  | "enableFailed"
  /** They were not turned on: a limit was reached. */
  | "limitExceeded"
  /** They were not turned on: they wanted to change too many fields. */
  | "tooManyChanges"
  /** They did not run for a value; the user may turn them on again, which calculates anew. */
  | "notRun"
  /** They went off with the worker, which ended for another reason; the user may turn them on again. */
  | "lost";

export type FormScriptsView = {
  /** Null when there is nothing to turn on. */
  kind: FormScriptsKind | null;
  status: FormScriptsStatus;
  /** The bar that offers to turn them on is shown. */
  offered: boolean;
  notice: FormScriptNotice | null;
  /** Each kind once, in the order of `BLOCKED_SCRIPT_ACTIONS`. */
  blocked: readonly BlockedScriptAction[];
};

type ChangedByUser = Pick<FormField, "id" | "password">;

/** Fields changed in the moment before the main process says which have scripts. */
const MAX_EARLY_FIELDS = 100;

/**
 * Whether the first change of `field` is when the scripts are offered (ADR 0045): any field of a
 * form that calculates, and otherwise only a field with scripts of its own. The value of a
 * password field never reaches the document, nor the scripts.
 */
export function changeOffersScripts(
  field: ChangedByUser,
  scripts: Pick<FormScripts, "fields" | "calculates">,
): boolean {
  return !field.password && (scripts.calculates || scripts.fields.includes(field.id));
}

/** The form scripts of one tab, which shows one file: they outlive the document's ids. */
export class TabFormScripts {
  private view: FormScriptsView = { kind: null, status: "off", offered: false, notice: null, blocked: [] };
  private readonly listeners = new Set<() => void>();
  private found: FormScripts | null = null;
  private loading: Promise<void> | null = null;
  /** The user has chosen: the offer does not come back by itself. */
  private answered = false;
  private readonly early: ChangedByUser[] = [];
  /** Counts the times the file was closed in the tab, so that an answer about an earlier one is dropped. */
  private closed = 0;
  private readonly api: Pick<FormScriptsApi, "get" | "enable">;

  constructor(api: Pick<FormScriptsApi, "get" | "enable">) {
    this.api = api;
  }

  readonly getView = (): FormScriptsView => this.view;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private update(change: Partial<FormScriptsView>) {
    this.view = { ...this.view, ...change };
    for (const listener of this.listeners) listener();
  }

  /** The tab's file is closed, maybe to be opened again: its worker, and what ran in it, is gone. */
  fileClosed() {
    this.closed += 1;
    this.found = null;
    this.loading = null;
    this.early.length = 0;
    const { status } = this.view;
    const wereOn = status === "on" || status === "enabling";
    this.update({ kind: null, offered: false, ...(wereOn && { status: "off", notice: "lost" }) });
  }

  /** Asks which scripts the document has: once, and again only if that failed. Runs none. */
  load(doc: DocumentId): Promise<void> {
    if (this.loading) return this.loading;
    const closed = this.closed;
    this.loading = this.api.get(doc).then(
      (found) => {
        if (closed === this.closed) this.learn(found);
      },
      () => {
        if (closed === this.closed) this.loading = null;
      },
    );
    return this.loading;
  }

  private learn(found: FormScripts) {
    this.found = found;
    if (found.state === "off" || found.state === "on") {
      // Even if the main process has them on: in this page the user has not turned them on.
      this.update({ kind: found.calculates ? "calculates" : found.fields.length > 0 ? "formats" : null });
    } else if (this.view.status !== "stopped") {
      if (found.state === "stopped") this.stop("stopped");
      // Said at the first change, when they would have been offered.
      else if (found.state === "tooLarge") this.stop(null);
    }
    for (const field of this.early.splice(0)) this.changed(field);
  }

  /** The user changed `field` (going into it, or leaving it, is no change). */
  changed(field: ChangedByUser) {
    if (this.answered || this.view.offered) return;
    if (this.found === null) {
      if (this.early.length < MAX_EARLY_FIELDS) this.early.push(field);
      return;
    }
    if (this.found.state === "tooLarge") {
      if (field.password) return;
      this.answered = true;
      this.update({ notice: "tooLarge" });
    } else if (this.view.status === "off" && this.view.kind !== null && changeOffersScripts(field, this.found)) {
      this.update({ offered: true });
    }
  }

  /** Whether the scripts of `field` run, or would if the user turned them on. */
  handles(field: ChangedByUser): boolean {
    return (
      this.view.status !== "stopped" && this.view.kind !== null && this.found?.fields.includes(field.id) === true
    );
  }

  /** The user leaves the scripts off, or turns them off: later values do not go to them. */
  turnOff() {
    this.answered = true;
    this.update({ offered: false, ...(this.view.status === "on" && { status: "off" }) });
  }

  /**
   * The user turns the scripts on. `queue` runs its work after the values that are on their way,
   * so that the scripts calculate with them, and before those that come later, which go to the
   * scripts: none is lost or put in twice.
   */
  turnOn(latestDoc: LatestDoc, queue: (work: () => Promise<void>) => Promise<void>): Promise<void> {
    if (this.view.status !== "off" || this.view.kind === null) return Promise.resolve();
    this.answered = true;
    this.update({ status: "enabling", offered: false, notice: null });
    const closed = this.closed;
    const current = () => closed === this.closed && this.view.status === "enabling";
    return queue(async () => {
      if (!current()) return;
      try {
        const outcome = await withScripts(latestDoc, (doc) => this.api.enable(doc));
        if (outcome.kind === "notEnabled") throw new Error("the scripts were not turned on");
        // The main process has turned them off again.
        if (outcome.kind === "tooManyChanges") {
          if (current()) this.update({ status: "off", notice: "tooManyChanges" });
        } else if (current()) this.update({ status: "on" });
        // Even if the file is closed: a worker stopped with its scripts may need the password again.
        this.record(outcome);
      } catch (error) {
        const notice = ipcErrorCode(error) === "limitExceeded" ? "limitExceeded" : "enableFailed";
        if (current()) this.update({ status: "off", notice });
      }
    });
  }

  /** Takes in how scripts ended: what they were kept from doing, and whether they are off now. */
  record(outcome: ScriptsOutcome) {
    switch (outcome.kind) {
      case "damaged":
        this.stop("damaged");
        return;
      case "stopped":
        this.stop(outcome.reason === "timeout" ? "timedOut" : "crashed");
        return;
      case "notEnabled":
        if (this.view.status === "on") this.update({ status: "off", notice: "lost" });
        return;
      default: {
        const blocked = BLOCKED_SCRIPT_ACTIONS.filter(
          (action) => this.view.blocked.includes(action) || outcome.blockedActions.includes(action),
        );
        if (blocked.length !== this.view.blocked.length) this.update({ blocked });
      }
    }
  }

  /** The scripts did not run for a value, which went in without them: what they calculated may be old. */
  notRun() {
    if (this.view.status === "on") this.update({ status: "off", notice: "notRun" });
  }

  dismissNotice() {
    this.update({ notice: null });
  }

  private stop(notice: FormScriptNotice | null) {
    this.update({ status: "stopped", offered: false, notice });
  }
}
