import { describe, expect, it, vi } from "vitest";

import { FormScripts, fieldAsksForScripts, type FormScriptOutcome } from "@/features/forms/formScripts";

const DONE: FormScriptOutcome = { kind: "done", blocked: [] };

function setup(enable: () => Promise<FormScriptOutcome> = () => Promise.resolve(DONE)) {
  const api = { enable: vi.fn(enable) };
  const scripts = new FormScripts(api);
  scripts.setAvailability("available");
  return { api, scripts };
}

/** An answer of the main process that the test gives when it wants to. */
function deferred() {
  let resolve!: (outcome: FormScriptOutcome) => void;
  const promise = new Promise<FormScriptOutcome>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

describe("FormScripts", () => {
  it("turns nothing on when a document opens", () => {
    const { api, scripts } = setup();
    expect(scripts.getState().consent).toBe("unasked");
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("does not ask in a form without scripts", async () => {
    const scripts = new FormScripts({ enable: vi.fn() });
    await expect(scripts.whenAnswered(1)).resolves.toBe(false);
    expect(scripts.getState().consent).toBe("unasked");
  });

  it("asks once, and turns scripts on for that document only after the user agrees", async () => {
    const { api, scripts } = setup();
    const first = scripts.whenAnswered(7);
    const second = scripts.whenAnswered(7);
    expect(scripts.getState().consent).toBe("asking");
    expect(api.enable).not.toHaveBeenCalled();
    scripts.answer(true);
    await expect(Promise.all([first, second])).resolves.toEqual([true, true]);
    expect(api.enable).toHaveBeenCalledExactlyOnceWith(7);
    // Later fields run without another question.
    await expect(scripts.whenAnswered(8)).resolves.toBe(true);
    expect(scripts.getState().consent).toBe("running");
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it("does not ask again, and never turns scripts on, once the user declined", async () => {
    const { api, scripts } = setup();
    const asked = scripts.whenAnswered(7);
    scripts.answer(false);
    await expect(asked).resolves.toBe(false);
    // A second answer (a click that was already on its way) changes nothing.
    scripts.answer(true);
    await expect(scripts.whenAnswered(8)).resolves.toBe(false);
    expect(scripts.getState().consent).toBe("declined");
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("ignores an answer nobody asked for", () => {
    const { api, scripts } = setup();
    scripts.answer(true);
    expect(scripts.getState().consent).toBe("unasked");
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("never asks when the scripts are over 1 MB, and says why", async () => {
    const api = { enable: vi.fn() };
    const scripts = new FormScripts(api);
    scripts.setAvailability("tooLarge");
    await expect(scripts.whenAnswered(1)).resolves.toBe(false);
    expect(scripts.getState()).toMatchObject({ consent: "stopped", notice: "tooLarge" });
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("stops for good when a field's scripts run too long", async () => {
    const { api, scripts } = setup();
    const asked = scripts.whenAnswered(1);
    scripts.answer(true);
    await asked;
    scripts.record({ kind: "timedOut" });
    expect(scripts.getState()).toMatchObject({ consent: "stopped", notice: "timedOut" });
    scripts.dismissNotice();
    expect(scripts.getState().notice).toBeNull();
    await expect(scripts.whenAnswered(2)).resolves.toBe(false);
    expect(api.enable).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["run too long", () => Promise.resolve<FormScriptOutcome>({ kind: "timedOut" }), "timedOut"],
    ["are too large", () => Promise.resolve<FormScriptOutcome>({ kind: "tooLarge" }), "tooLarge"],
    ["cannot be turned on", () => Promise.reject(new Error("no worker")), "failed"],
  ])("does not run scripts that %s when they are turned on", async (_why, enable, notice) => {
    const { scripts } = setup(enable);
    const asked = scripts.whenAnswered(1);
    scripts.answer(true);
    await expect(asked).resolves.toBe(false);
    expect(scripts.getState()).toMatchObject({ consent: "stopped", notice });
  });

  it("collects what scripts tried to do: each kind once, in one order", async () => {
    const { scripts } = setup(() => Promise.resolve({ kind: "done", blocked: ["print"] }));
    const asked = scripts.whenAnswered(1);
    scripts.answer(true);
    await asked;
    scripts.record({ kind: "done", blocked: ["submitForm", "alert", "print"] });
    expect(scripts.getState().blocked).toEqual(["alert", "print", "submitForm"]);
    const changed = vi.fn();
    scripts.subscribe(changed);
    scripts.record({ kind: "done", blocked: ["alert"] });
    expect(changed).not.toHaveBeenCalled();
  });

  it("lets nobody wait for a document that is gone, nor turns anything on when the answer is late", async () => {
    const late = deferred();
    const { scripts } = setup(() => late.promise);
    const asked = scripts.whenAnswered(1);
    scripts.answer(true);
    scripts.dispose();
    await expect(asked).resolves.toBe(false);
    late.resolve(DONE);
    await late.promise;
    expect(scripts.getState().consent).toBe("stopped");
  });
});

describe("fieldAsksForScripts", () => {
  it("is for fields with scripts, but not passwords, which never reach the document", () => {
    expect(fieldAsksForScripts({ hasScript: true, password: false })).toBe(true);
    expect(fieldAsksForScripts({ hasScript: false, password: false })).toBe(false);
    expect(fieldAsksForScripts({ hasScript: true, password: true })).toBe(false);
  });
});
