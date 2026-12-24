// Whether the scripts of a form's fields may run in this tab (#908, ADR 0021): nothing runs when
// a document opens; the user is asked once, the first time they type in or leave a field that has
// scripts, and the answer lasts as long as the document is open here. Nothing is remembered.

import type { DocumentId, FormField } from "@/ipc/generated/contract";

/** What a script tried to do outside the form's fields, in the order the banner names them. */
export const BLOCKED_FORM_ACTIONS = ["alert", "print", "launchUrl", "mailDoc", "submitForm", "menuItem"] as const;
export type BlockedFormAction = (typeof BLOCKED_FORM_ACTIONS)[number];

/** `tooLarge`: the document's scripts are over 1 MB together, so they are neither offered nor run. */
export type FormScriptAvailability = "none" | "available" | "tooLarge";

/** How a request that ran scripts ended. After `timedOut` the document is open again, scripts off. */
export type FormScriptOutcome =
  | { kind: "done"; blocked: readonly BlockedFormAction[] }
  | { kind: "timedOut" }
  | { kind: "tooLarge" };

/** All that asking for consent needs from the main process. */
export type FormScriptsApi = {
  /** Turns scripts on for the document; the document's own scripts run now, not before. */
  enable(doc: DocumentId): Promise<FormScriptOutcome>;
};

export type FormScriptConsent =
  | "unasked"
  | "asking"
  /** The user agreed; the worker is turning scripts on. */
  | "enabling"
  | "running"
  | "declined"
  /** Off for good in this tab: they ran too long, are too large, or could not be turned on. */
  | "stopped";

export type FormScriptNotice = "tooLarge" | "timedOut" | "failed";

export type FormScriptsState = {
  availability: FormScriptAvailability;
  consent: FormScriptConsent;
  notice: FormScriptNotice | null;
  /** Each kind once, in the order of `BLOCKED_FORM_ACTIONS`. */
  blocked: readonly BlockedFormAction[];
};

export const INITIAL_FORM_SCRIPTS: FormScriptsState = {
  availability: "none",
  consent: "unasked",
  notice: null,
  blocked: [],
};

/** Whether typing in or leaving `field` is a reason to ask. A password never reaches the document. */
export function fieldAsksForScripts(field: Pick<FormField, "hasScript" | "password">): boolean {
  return field.hasScript && !field.password;
}

/**
 * One open document's consent. Another document gets another instance, so an answer that arrives
 * late cannot turn anything on in the document that replaced it.
 */
export class FormScripts {
  private state = INITIAL_FORM_SCRIPTS;
  private readonly listeners = new Set<() => void>();
  /** Those waiting for the user's answer, and for scripts to be on. */
  private waiting: ((running: boolean) => void)[] = [];
  private doc: DocumentId | null = null;
  private readonly api: FormScriptsApi;

  constructor(api: FormScriptsApi) {
    this.api = api;
  }

  readonly getState = (): FormScriptsState => this.state;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private update(change: Partial<FormScriptsState>) {
    this.state = { ...this.state, ...change };
    for (const listener of this.listeners) listener();
  }

  /** What the worker found in the document. */
  setAvailability(availability: FormScriptAvailability) {
    if (availability === this.state.availability) return;
    this.update({ availability });
    if (availability === "tooLarge") this.stop("tooLarge");
  }

  /**
   * Resolves to whether scripts run, asking the user first if they were never asked. Everything
   * that happens while the question is open waits for the same answer.
   */
  whenAnswered(doc: DocumentId): Promise<boolean> {
    const { availability, consent } = this.state;
    if (consent === "running") return Promise.resolve(true);
    if (consent === "declined" || consent === "stopped" || availability !== "available") {
      return Promise.resolve(false);
    }
    const answered = new Promise<boolean>((resolve) => this.waiting.push(resolve));
    if (consent === "unasked") {
      this.doc = doc;
      this.update({ consent: "asking" });
    }
    return answered;
  }

  /** The user's answer. Only the first one counts. */
  answer(run: boolean) {
    if (this.state.consent !== "asking" || this.doc === null) return;
    if (!run) {
      this.update({ consent: "declined" });
      this.release(false);
      return;
    }
    this.update({ consent: "enabling" });
    this.api.enable(this.doc).then(
      (outcome) => {
        // The document was closed, or something else stopped them, in the meantime.
        if (this.state.consent !== "enabling") return;
        if (outcome.kind === "done") this.update({ consent: "running" });
        this.record(outcome);
        if (outcome.kind === "done") this.release(true);
      },
      () => {
        if (this.state.consent === "enabling") this.stop("failed");
      },
    );
  }

  /** Takes in how a field's scripts ended. */
  record(outcome: FormScriptOutcome) {
    if (outcome.kind !== "done") {
      this.stop(outcome.kind);
      return;
    }
    const blocked = BLOCKED_FORM_ACTIONS.filter(
      (action) => this.state.blocked.includes(action) || outcome.blocked.includes(action),
    );
    if (blocked.length !== this.state.blocked.length) this.update({ blocked });
  }

  dismissNotice() {
    this.update({ notice: null });
  }

  /** The document is gone: nobody waits for an answer any more, and none is acted on. */
  dispose() {
    if (this.state.consent !== "declined") this.update({ consent: "stopped" });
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
