import { describe, expect, it, vi } from "vitest";

import { TabFormScripts, fieldAsksForScripts, withLatest, type FormScriptsApi } from "@/features/forms/formScripts";
import type { DocumentId, FormScriptOutcome, FormScripts, FormScriptsState } from "@/ipc/generated/contract";

const done = (extra: Partial<Extract<FormScriptOutcome, { kind: "done" }>> = {}): FormScriptOutcome => ({
  kind: "done",
  accepted: true,
  keystroke: null,
  changedFields: [],
  blockedActions: [],
  ...extra,
});
const unknownDocument = { code: "unknownDocument", message: "no such open document" };

/** The field with scripts, one without, and a password. */
const AMOUNT = { id: 4, password: false };
const NAME = { id: 5, password: false };
const doc = (id: DocumentId) => () => id;

async function setup({
  state = "off" as FormScriptsState,
  enable = (): Promise<FormScriptOutcome> => Promise.resolve(done()),
  whenQuiet = undefined as (() => Promise<void>) | undefined,
} = {}) {
  const found: FormScripts = { state, fields: [AMOUNT.id], calculates: true };
  const api = { get: vi.fn(() => Promise.resolve(found)), enable: vi.fn<FormScriptsApi["enable"]>(() => enable()) };
  const scripts = new TabFormScripts(api, whenQuiet);
  await scripts.load(1);
  /** Waits until the question is shown. */
  const asking = () => vi.waitFor(() => expect(scripts.getView().consent).toBe("asking"));
  return { api, scripts, asking };
}

describe("TabFormScripts", () => {
  it("turns nothing on when a document opens", async () => {
    const { api, scripts } = await setup();
    expect(scripts.getView()).toMatchObject({ availability: "available", consent: "unasked" });
    expect(api.enable).not.toHaveBeenCalled();
  });

  it.each(["none", "notAllowed", "tooLarge"] as const)("does not ask when the scripts are %s", async (state) => {
    const { api, scripts } = await setup({ state });
    await expect(scripts.ready(AMOUNT, doc(1))).resolves.toBe(false);
    expect(scripts.getView().notice).toBe(state === "tooLarge" ? "tooLarge" : null);
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("knows that scripts still run after the page was loaded again", async () => {
    const { api, scripts } = await setup({ state: "on" });
    await expect(scripts.ready(NAME, doc(1))).resolves.toBe(true);
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("asks once, only for a field with scripts, and turns them on only after the user agrees", async () => {
    const { api, scripts, asking } = await setup();
    await expect(scripts.ready(NAME, doc(1))).resolves.toBe(false);
    expect(scripts.getView().consent).toBe("unasked");
    const waiting = [scripts.ready(AMOUNT, doc(1)), scripts.ready(AMOUNT, doc(1))];
    await asking();
    expect(api.enable).not.toHaveBeenCalled();
    scripts.answer(true);
    await expect(Promise.all(waiting)).resolves.toEqual([true, true]);
    // From now on every field's value goes to the scripts: a total may depend on it.
    await expect(scripts.ready(NAME, doc(2))).resolves.toBe(true);
    expect(api.enable).toHaveBeenCalledExactlyOnceWith(1);
  });

  it("does not ask again, and never turns scripts on, once the user declined", async () => {
    const { api, scripts, asking } = await setup();
    const asked = scripts.ready(AMOUNT, doc(1));
    await asking();
    scripts.answer(false);
    await expect(asked).resolves.toBe(false);
    // A click that was already on its way changes nothing.
    scripts.answer(true);
    await expect(scripts.ready(AMOUNT, doc(1))).resolves.toBe(false);
    expect(scripts.getView().consent).toBe("declined");
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("asks only when the user is not in the middle of typing", async () => {
    let quiet!: () => void;
    const { scripts, asking } = await setup({ whenQuiet: () => new Promise((resolve) => (quiet = resolve)) });
    void scripts.ready(AMOUNT, doc(1));
    await vi.waitFor(() => expect(quiet).toBeDefined());
    expect(scripts.getView().consent).toBe("unasked");
    quiet();
    await asking();
  });

  it("uses the id the document has when the user answers", async () => {
    const { api, scripts, asking } = await setup();
    let id = 1;
    const asked = scripts.ready(AMOUNT, () => id);
    await asking();
    // An undo that was on its way gave the document another id.
    id = 2;
    scripts.answer(true);
    await expect(asked).resolves.toBe(true);
    expect(api.enable).toHaveBeenCalledExactlyOnceWith(2);
  });

  it("waits for the document that the document's own scripts changed", async () => {
    let id = 1;
    const { scripts, asking } = await setup({
      enable: () => Promise.resolve(done({ changedFields: [{ page: 0, field: 5, value: "x", shown: null }] })),
    });
    const asked = scripts.ready(AMOUNT, () => id);
    await asking();
    scripts.answer(true);
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(scripts.getView().consent).toBe("enabling");
    id = 2;
    await expect(asked).resolves.toBe(true);
  });

  it.each([
    ["run too long", () => Promise.resolve<FormScriptOutcome>({ kind: "stopped", reason: "timeout" }), "timedOut"],
    ["end the worker", () => Promise.resolve<FormScriptOutcome>({ kind: "stopped", reason: "workerFailed" }), "failed"],
    ["cannot be turned on", () => Promise.reject(new Error("no worker")), "failed"],
  ])("does not go on with scripts that %s when they are turned on", async (_why, enable, notice) => {
    const { api, scripts, asking } = await setup({ enable });
    const asked = scripts.ready(AMOUNT, doc(1));
    await asking();
    scripts.answer(true);
    await expect(asked).resolves.toBe(false);
    expect(scripts.getView()).toMatchObject({ consent: "stopped", notice });
    scripts.dismissNotice();
    await expect(scripts.ready(AMOUNT, doc(1))).resolves.toBe(false);
    expect(scripts.getView().notice).toBeNull();
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it("collects what scripts tried to do: each kind once, in one order", async () => {
    const { scripts } = await setup({ state: "on" });
    scripts.record(done({ blockedActions: ["print"] }));
    scripts.record({ kind: "tooManyChanges", blockedActions: ["submitForm", "alert", "print"] });
    expect(scripts.getView()).toMatchObject({ blocked: ["alert", "print", "submitForm"], consent: "running" });
    const changed = vi.fn();
    scripts.subscribe(changed);
    scripts.record(done({ blockedActions: ["alert"] }));
    expect(changed).not.toHaveBeenCalled();
  });

  it("lets nobody wait once the tab is closed, not even who asks later", async () => {
    const { scripts, asking } = await setup();
    const detach = scripts.attach();
    const asked = scripts.ready(AMOUNT, doc(1));
    await asking();
    detach();
    await expect(asked).resolves.toBe(false);
    await expect(scripts.ready(AMOUNT, doc(1))).resolves.toBe(false);
  });

  it("takes the question back when the file is opened again, and asks anew", async () => {
    const { api, scripts, asking } = await setup();
    const asked = scripts.ready(AMOUNT, doc(1));
    await asking();
    scripts.fileOpened();
    await expect(asked).resolves.toBe(false);
    expect(scripts.getView()).toMatchObject({ consent: "unasked", availability: "none" });
    void scripts.ready(AMOUNT, doc(9));
    await asking();
    expect(api.get).toHaveBeenLastCalledWith(9);
  });

  it("keeps the user's no when the file is opened again, and does not turn scripts on by itself", async () => {
    const declined = await setup();
    void declined.scripts.ready(AMOUNT, doc(1));
    await declined.asking();
    declined.scripts.answer(false);
    declined.scripts.fileOpened();
    await expect(declined.scripts.ready(AMOUNT, doc(9))).resolves.toBe(false);

    const running = await setup({ state: "on" });
    running.scripts.fileOpened();
    expect(running.scripts.getView()).toMatchObject({ consent: "stopped", notice: "failed" });
    await expect(running.scripts.ready(AMOUNT, doc(9))).resolves.toBe(false);
    expect(running.api.enable).not.toHaveBeenCalled();
  });

  it("drops an answer about the document that was there before", async () => {
    let answer!: (found: FormScripts) => void;
    const scripts = new TabFormScripts({ get: () => new Promise((resolve) => (answer = resolve)), enable: vi.fn() });
    const loaded = scripts.load(1);
    scripts.fileOpened();
    answer({ state: "off", fields: [AMOUNT.id], calculates: false });
    await loaded;
    expect(scripts.getView().availability).toBe("none");
  });

  it("asks the main process again when it could not say which scripts there are", async () => {
    const get = vi.fn<(doc: DocumentId) => Promise<FormScripts>>(() => Promise.reject(new Error("unsupported")));
    const scripts = new TabFormScripts({ get, enable: vi.fn() });
    await scripts.load(1);
    expect(scripts.mayAsk(AMOUNT)).toBe(false);
    await expect(scripts.ready(AMOUNT, doc(1))).resolves.toBe(false);
    expect(get).toHaveBeenCalledTimes(2);
  });
});

describe("withLatest", () => {
  it("tries once more with the document's new id, and only for an id that was not known", async () => {
    let id: DocumentId = 1;
    const work = vi.fn((used: DocumentId) => {
      if (used === 1) {
        id = 2;
        return Promise.reject(unknownDocument);
      }
      return Promise.resolve("ok");
    });
    await expect(withLatest(() => id, work)).resolves.toEqual({ doc: 2, answer: "ok" });
    const failing = vi.fn(() => Promise.reject({ code: "internal", message: "" }));
    await expect(withLatest(() => id, failing)).rejects.toMatchObject({ code: "internal" });
    expect(failing).toHaveBeenCalledTimes(1);
  });
});

describe("fieldAsksForScripts", () => {
  it("is for the fields with scripts of their own (ADR 0021), but not passwords", () => {
    const scripts = { fields: [4], calculates: true };
    expect(fieldAsksForScripts({ id: 4, password: false }, scripts)).toBe(true);
    expect(fieldAsksForScripts({ id: 5, password: false }, scripts)).toBe(false);
    expect(fieldAsksForScripts({ id: 4, password: true }, scripts)).toBe(false);
  });
});
