import { describe, expect, it, vi } from "vitest";

import { TabFormScripts, withLatest, type FormScriptsApi } from "@/features/forms/formScripts";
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
const PASSWORD = { id: 4, password: true };
const doc = (id: DocumentId) => () => id;
const atOnce = (work: () => Promise<void>) => work();

async function setup({
  state = "off" as FormScriptsState,
  calculates = true,
  fields = [AMOUNT.id],
  enable = (): Promise<FormScriptOutcome> => Promise.resolve(done()),
} = {}) {
  const found: FormScripts = { state, fields, calculates };
  const api = {
    get: vi.fn<FormScriptsApi["get"]>(() => Promise.resolve(found)),
    enable: vi.fn<FormScriptsApi["enable"]>(() => enable()),
  };
  const scripts = new TabFormScripts(api);
  await scripts.load(1);
  return { api, scripts };
}

describe("TabFormScripts", () => {
  it("offers nothing and turns nothing on when a document opens", async () => {
    const { api, scripts } = await setup();
    expect(scripts.getView()).toMatchObject({ kind: "calculates", status: "off", offered: false, notice: null });
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("offers them at the first change of any field when the form calculates", async () => {
    const { scripts } = await setup();
    scripts.changed(PASSWORD);
    expect(scripts.getView().offered).toBe(false);
    scripts.changed(NAME);
    expect(scripts.getView()).toMatchObject({ offered: true, kind: "calculates", status: "off" });
  });

  it("offers them only for a field with scripts when they only check and format", async () => {
    const { scripts } = await setup({ calculates: false });
    scripts.changed(NAME);
    expect(scripts.getView()).toMatchObject({ offered: false, kind: "formats" });
    scripts.changed(AMOUNT);
    expect(scripts.getView().offered).toBe(true);
  });

  it.each(["none", "notAllowed"] as const)("has nothing to offer when the scripts are %s", async (state) => {
    const { api, scripts } = await setup({ state, calculates: false, fields: [] });
    scripts.changed(AMOUNT);
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView()).toMatchObject({ kind: null, offered: false, notice: null, status: "off" });
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("says that they are too large at the first change, once, and cannot turn them on", async () => {
    const { api, scripts } = await setup({ state: "tooLarge", calculates: false, fields: [] });
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice: null });
    scripts.changed(NAME);
    expect(scripts.getView().notice).toBe("tooLarge");
    scripts.dismissNotice();
    scripts.changed(NAME);
    expect(scripts.getView()).toMatchObject({ notice: null, offered: false });
    await scripts.turnOn(doc(1), atOnce);
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("says that they were stopped earlier in the tab, and cannot turn them on", async () => {
    const { api, scripts } = await setup({ state: "stopped" });
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice: "stopped" });
    scripts.changed(AMOUNT);
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView().offered).toBe(false);
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("does not take scripts for on that the user has not turned on in this page", async () => {
    const { scripts } = await setup({ state: "on" });
    expect(scripts.getView().status).toBe("off");
    scripts.changed(NAME);
    expect(scripts.getView().offered).toBe(true);
  });

  it("remembers a change made before it was known which scripts there are", async () => {
    let answer!: (found: FormScripts) => void;
    const scripts = new TabFormScripts({ get: () => new Promise((resolve) => (answer = resolve)), enable: vi.fn() });
    const loaded = scripts.load(1);
    scripts.changed(AMOUNT);
    expect(scripts.getView().offered).toBe(false);
    answer({ state: "off", fields: [AMOUNT.id], calculates: false });
    await loaded;
    expect(scripts.getView().offered).toBe(true);
  });

  it("does not offer them again once kept off, but can still turn them on, and off again", async () => {
    const { api, scripts } = await setup();
    scripts.changed(NAME);
    scripts.turnOff();
    scripts.changed(AMOUNT);
    expect(scripts.getView()).toMatchObject({ offered: false, status: "off" });
    expect(api.enable).not.toHaveBeenCalled();
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView().status).toBe("on");
    scripts.turnOff();
    scripts.changed(AMOUNT);
    expect(scripts.getView()).toMatchObject({ offered: false, status: "off" });
    await scripts.turnOn(doc(2), atOnce);
    expect(scripts.getView().status).toBe("on");
    expect(api.enable.mock.calls).toEqual([[1], [2]]);
  });

  it("turns them on once, however often it is asked to", async () => {
    const { api, scripts } = await setup();
    await Promise.all([scripts.turnOn(doc(1), atOnce), scripts.turnOn(doc(1), atOnce)]);
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it("uses the id the document has when its turn comes", async () => {
    const { api, scripts } = await setup();
    let id = 1;
    await scripts.turnOn(
      () => id,
      (work) => {
        id = 2;
        return work();
      },
    );
    expect(api.enable).toHaveBeenCalledExactlyOnceWith(2);
  });

  it("waits for the document that the recalculation made", async () => {
    let id = 1;
    const { scripts } = await setup({
      enable: () => Promise.resolve(done({ changedFields: [{ page: 0, field: 5, value: "x", shown: null }] })),
    });
    const on = scripts.turnOn(() => id, atOnce);
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(scripts.getView().status).toBe("enabling");
    id = 2;
    await on;
    expect(scripts.getView().status).toBe("on");
  });

  it.each([
    ["timeout", "timedOut"],
    ["workerFailed", "crashed"],
  ] as const)("cannot turn them on again after %s", async (reason, notice) => {
    const { api, scripts } = await setup({ enable: () => Promise.resolve({ kind: "stopped", reason }) });
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice });
    await scripts.turnOn(doc(1), atOnce);
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it("does not turn them on in a file that was closed before their turn", async () => {
    const { api, scripts } = await setup();
    let turn!: () => Promise<void>;
    const on = scripts.turnOn(doc(1), (work) => new Promise((resolve) => (turn = () => work().then(resolve))));
    scripts.fileClosed();
    await turn();
    await on;
    expect(api.enable).not.toHaveBeenCalled();
    expect(scripts.getView()).toMatchObject({ status: "off", notice: "lost" });
  });

  it.each(["done", "tooManyChanges", "failed"])("stays off when the file is closed before the answer (%s)", async (kind) => {
    let answer!: () => void;
    const { scripts } = await setup({
      enable: () =>
        new Promise((resolve, reject) => {
          answer = () =>
            kind === "failed" ? reject(new Error()) : resolve(kind === "done" ? done() : { kind: "tooManyChanges", blockedActions: [] });
        }),
    });
    const on = scripts.turnOn(doc(1), atOnce);
    scripts.fileClosed();
    answer();
    await on;
    expect(scripts.getView()).toMatchObject({ status: "off", notice: "lost" });
  });

  it("cannot turn them on in a damaged file, and does not offer them again there", async () => {
    const { api, scripts } = await setup({ enable: () => Promise.reject({ code: "corrupted", message: "" }) });
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice: "damaged" });
    // The main process opened the file again, and says `off`.
    scripts.fileClosed();
    await scripts.load(9);
    scripts.changed(AMOUNT);
    await scripts.turnOn(doc(9), atOnce);
    expect(scripts.getView()).toMatchObject({ status: "stopped", offered: false, notice: "damaged" });
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["the call fails", () => Promise.reject(new Error("no worker"))],
    ["they are refused", () => Promise.resolve<FormScriptOutcome>({ kind: "notEnabled" })],
  ])("can be asked again when %s", async (_why, enable) => {
    const { api, scripts } = await setup({ enable });
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView()).toMatchObject({ status: "off", notice: "enableFailed" });
    api.enable.mockResolvedValue(done());
    await scripts.turnOn(doc(1), atOnce);
    expect(scripts.getView()).toMatchObject({ status: "on", notice: null });
  });

  it("collects what scripts tried to do: each kind once, in one order", async () => {
    const { scripts } = await setup();
    await scripts.turnOn(doc(1), atOnce);
    scripts.record(done({ blockedActions: ["print"] }));
    scripts.record({ kind: "tooManyChanges", blockedActions: ["submitForm", "alert", "print"] });
    expect(scripts.getView()).toMatchObject({ blocked: ["alert", "print", "submitForm"], status: "on" });
    const changed = vi.fn();
    scripts.subscribe(changed);
    scripts.record(done({ blockedActions: ["alert"] }));
    expect(changed).not.toHaveBeenCalled();
  });

  it("is off, and says so, when the file was opened again with scripts on", async () => {
    const { api, scripts } = await setup();
    await scripts.turnOn(doc(1), atOnce);
    scripts.fileClosed();
    await scripts.load(9);
    expect(scripts.getView()).toMatchObject({ status: "off", notice: "lost", kind: "calculates" });
    expect(api.get).toHaveBeenLastCalledWith(9);
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it("keeps why they were stopped when the file is opened again, whichever comes first", async () => {
    const { api, scripts } = await setup();
    await scripts.turnOn(doc(1), atOnce);
    api.get.mockResolvedValue({ state: "stopped", fields: [AMOUNT.id], calculates: true });
    scripts.fileClosed();
    await scripts.load(9);
    scripts.record({ kind: "stopped", reason: "timeout" });
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice: "timedOut" });
    scripts.fileClosed();
    await scripts.load(10);
    expect(scripts.getView()).toMatchObject({ status: "stopped", notice: "timedOut" });
  });

  it("offers them anew when the file is opened again before the user chose, and not after", async () => {
    const { scripts } = await setup();
    scripts.changed(NAME);
    scripts.fileClosed();
    expect(scripts.getView().offered).toBe(false);
    await scripts.load(9);
    scripts.changed(NAME);
    expect(scripts.getView().offered).toBe(true);
    scripts.turnOff();
    scripts.fileClosed();
    await scripts.load(10);
    scripts.changed(NAME);
    expect(scripts.getView().offered).toBe(false);
  });

  it("drops an answer about the document that was there before", async () => {
    let answer!: (found: FormScripts) => void;
    const scripts = new TabFormScripts({ get: () => new Promise((resolve) => (answer = resolve)), enable: vi.fn() });
    const loaded = scripts.load(1);
    scripts.fileClosed();
    answer({ state: "off", fields: [AMOUNT.id], calculates: false });
    await loaded;
    expect(scripts.getView().kind).toBeNull();
  });

  it("asks the main process again when it could not say which scripts there are", async () => {
    const get = vi.fn<FormScriptsApi["get"]>(() => Promise.reject(new Error("unsupported")));
    const scripts = new TabFormScripts({ get, enable: vi.fn() });
    await scripts.load(1);
    await scripts.load(1);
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
