import { describe, expect, it } from "vitest";

import {
  initialTabs,
  isUnsaved,
  reduceTabs,
  shellState,
  toShellDocument,
  type TabsAction,
  type TabsState,
} from "@/features/tabs/model";
import type { DocumentInfo, OpenEvent } from "@/ipc/generated/contract";

const info = (doc: number, displayName: string): DocumentInfo => ({
  doc,
  displayName,
  pages: [{ widthPt: 612, heightPt: 792 }],
  hasOutline: true,
  hasForm: false,
  security: { findings: [], scanComplete: true, remoteAddresses: [] },
  permissions: { copy: true, print: true, printHighQuality: true, modify: true, assemble: true, annotate: true, fillForms: true },
  unsaved: false,
  encrypted: false,
  canUndo: false,
  canRedo: false,
  recovery: "none",
  passwordRemembered: false,
  passwordRecalled: false,
  sensitive: false,
  pageLabels: null,
  hiddenLayerCount: 0,
  hiddenLayersTruncated: false,
});

const event = (e: OpenEvent): TabsAction => ({ type: "event", event: e });
const run = (actions: TabsAction[], state: TabsState = initialTabs) => actions.reduce(reduceTabs, state);
const names = (state: TabsState) => state.tabs.map((tab) => tab.displayName);

describe("tabs", () => {
  it("adds a tab per opening file and shows the newest", () => {
    const state = run([
      event({ kind: "opening", tab: 1, displayName: "a.pdf" }),
      event({ kind: "opening", tab: 2, displayName: "b.pdf" }),
    ]);
    expect(names(state)).toEqual(["a.pdf", "b.pdf"]);
    expect(state.active).toBe(2);
    expect(shellState(state.tabs[0]!)).toEqual({ kind: "loading", displayName: "a.pdf" });
  });

  it("fills a tab in when its file opened or failed, without switching to it", () => {
    const state = run([
      event({ kind: "opening", tab: 1, displayName: "a.pdf" }),
      event({ kind: "opening", tab: 2, displayName: "b.pdf" }),
      event({ kind: "opened", tab: 1, info: info(9, "a.pdf") }),
      event({ kind: "failed", tab: 2, displayName: "b.pdf", error: { code: "notPdf", message: "" } }),
    ]);
    expect(state.active).toBe(2);
    expect(state.tabs[0]!.content).toMatchObject({ kind: "open", hasOutline: true });
    expect(shellState(state.tabs[1]!)).toEqual({ kind: "error", code: "notPdf", displayName: "b.pdf" });
  });

  it("rebuilds the tabs of a reloaded page from the main process's snapshot", () => {
    const state = run([
      event({ kind: "opened", tab: 3, info: info(9, "a.pdf") }),
      event({ kind: "opened", tab: 5, info: info(10, "b.pdf") }),
    ]);
    expect(names(state)).toEqual(["a.pdf", "b.pdf"]);
    expect(state.active).toBe(3);
  });

  it("a tab asking for a password carries whether it may be remembered, and the document what became of it (B2-26)", () => {
    const asking = run([
      event({ kind: "opening", tab: 1, displayName: "機密.pdf" }),
      event({ kind: "passwordNeeded", tab: 1, displayName: "機密.pdf", wrong: false, canRemember: true, rememberedFailed: true }),
    ]);
    expect(shellState(asking.tabs[0]!)).toEqual({
      kind: "password",
      displayName: "機密.pdf",
      wrong: false,
      canRemember: true,
      rememberedFailed: true,
    });
    const document = toShellDocument({ ...info(9, "機密.pdf"), passwordRemembered: true, passwordRecalled: true });
    expect(document.passwordRemembered).toBe(true);
    expect(document.passwordRecalled).toBe(true);
    // That the password was not kept as asked is a notice, shown and dismissed like the others.
    const told = reduceTabs(asking, { type: "notRemembered", reason: "unavailable" });
    expect(told.notice).toEqual({ kind: "notRemembered", reason: "unavailable" });
    expect(reduceTabs(told, { type: "dismissNotice" }).notice).toBeNull();
  });

  it("an encrypted file's tab asks for the password, again after a wrong one", () => {
    const asking = run([
      event({ kind: "opening", tab: 1, displayName: "機密.pdf" }),
      event({ kind: "passwordNeeded", tab: 1, displayName: "機密.pdf", wrong: false, canRemember: false, rememberedFailed: false }),
    ]);
    expect(shellState(asking.tabs[0]!)).toEqual({
      kind: "password",
      displayName: "機密.pdf",
      wrong: false,
      canRemember: false,
      rememberedFailed: false,
    });
    const wrong = run(
      [
        event({ kind: "opening", tab: 1, displayName: "機密.pdf" }),
        event({ kind: "passwordNeeded", tab: 1, displayName: "機密.pdf", wrong: true, canRemember: false, rememberedFailed: false }),
      ],
      asking,
    );
    expect(wrong.tabs[0]!.content).toEqual({
      kind: "password",
      wrong: true,
      canRemember: false,
      rememberedFailed: false,
    });
    expect(run([event({ kind: "opened", tab: 1, info: info(9, "機密.pdf") })], wrong).tabs[0]!.content.kind).toBe("open");
  });

  it("a retry keeps the tab where it is and does not switch to it", () => {
    const failedOne = run([
      event({ kind: "failed", tab: 1, displayName: "a.pdf", error: { code: "workerCrashed", message: "" } }),
      event({ kind: "opening", tab: 2, displayName: "b.pdf" }),
    ]);
    const state = reduceTabs(failedOne, event({ kind: "opening", tab: 1, displayName: "a.pdf" }));
    expect(names(state)).toEqual(["a.pdf", "b.pdf"]);
    expect(state.active).toBe(2);
    expect(state.tabs[0]!.content).toEqual({ kind: "loading" });
  });

  it("closing the shown tab shows the one on its right, else the one on its left", () => {
    const three = run([1, 2, 3].map((tab) => event({ kind: "opening", tab, displayName: `${tab}.pdf` })));
    const middle = run([{ type: "activate", tab: 2 }, { type: "closed", tab: 2 }], three);
    expect(middle.active).toBe(3);
    const last = run([{ type: "closed", tab: 3 }], middle);
    expect(last.active).toBe(1);
    expect(run([{ type: "closed", tab: 1 }], last).active).toBeNull();
    // Closing another tab keeps the shown one.
    expect(run([{ type: "activate", tab: 1 }, { type: "closed", tab: 3 }], three).active).toBe(1);
  });

  it("ignores events for a tab the user closed", () => {
    const state = run([
      event({ kind: "opening", tab: 1, displayName: "a.pdf" }),
      { type: "closed", tab: 1 },
      event({ kind: "opened", tab: 1, info: info(9, "a.pdf") }),
    ]);
    expect(state.tabs).toEqual([]);
    expect(state.active).toBeNull();
  });

  it("steps through the tabs in both directions, wrapping around", () => {
    const three = run([1, 2, 3].map((tab) => event({ kind: "opening", tab, displayName: `${tab}.pdf` })));
    expect(run([{ type: "step", by: 1 }], three).active).toBe(1);
    expect(run([{ type: "step", by: -1 }], three).active).toBe(2);
    expect(run([{ type: "step", by: 1 }], initialTabs)).toBe(initialTabs);
  });

  it("keeps notices about the tab limit and failed commands until dismissed", () => {
    const limited = run([event({ kind: "tabLimit", ignoredFiles: 4 })]);
    expect(limited.notice).toEqual({ kind: "tabLimit", ignoredFiles: 4 });
    expect(run([{ type: "failed", code: "internal" }]).notice).toEqual({ kind: "failed", code: "internal" });
    expect(run([{ type: "dismissNotice" }], limited).notice).toBeNull();
  });

  it("an edited or saved document stays the same opened file; opening it again does not (B2-02)", () => {
    const opened = run([
      event({ kind: "opening", tab: 1, displayName: "a.pdf" }),
      event({ kind: "opened", tab: 1, info: info(9, "a.pdf") }),
    ]);
    const session = (state: TabsState) => {
      const content = state.tabs[0]?.content;
      return content?.kind === "open" ? content.document.session : undefined;
    };
    expect(session(opened)).toBe(9);
    // An edit gives the document a new id; it is still the file the tab opened.
    const edited = run([event({ kind: "opened", tab: 1, info: { ...info(12, "a.pdf"), unsaved: true } })], opened);
    expect(session(edited)).toBe(9);
    expect(isUnsaved(edited.tabs[0]!)).toBe(true);
    // Saved as another file: still the same session, under its new name.
    const saved = run([event({ kind: "opened", tab: 1, info: info(12, "b.pdf") })], edited);
    expect(saved.tabs[0]?.displayName).toBe("b.pdf");
    expect(session(saved)).toBe(9);
    expect(isUnsaved(saved.tabs[0]!)).toBe(false);
    // A tab that asked for a password again opens its file anew.
    const reopened = run(
      [
        event({ kind: "passwordNeeded", tab: 1, displayName: "b.pdf", wrong: false, canRemember: false, rememberedFailed: false }),
        event({ kind: "opened", tab: 1, info: info(15, "b.pdf") }),
      ],
      saved,
    );
    expect(session(reopened)).toBe(15);
  });

  it("keeps whether the window is out of screen captures, whatever the tabs do (B3-13)", () => {
    expect(initialTabs.captureProtection).toBe("off");
    const on = run([event({ kind: "captureProtection", state: "on" }), event({ kind: "opened", tab: 1, info: info(5, "a.pdf") })]);
    expect(on.captureProtection).toBe("on");
    expect(run([{ type: "closed", tab: 1 }], on).captureProtection).toBe("on");
    expect(run([event({ kind: "captureProtection", state: "failed" })], on).captureProtection).toBe("failed");
    expect(run([event({ kind: "captureProtection", state: "off" })], on).captureProtection).toBe("off");
  });

  it("keeps the window's close request until it is answered (B2-02)", () => {
    const asked = run([event({ kind: "closeRequested", tabs: [1, 2] })]);
    expect(asked.closeRequest).toEqual([1, 2]);
    expect(run([{ type: "dismissCloseRequest" }], asked).closeRequest).toBeNull();
  });

  it("tracks Explorer image PDF creation progress and clears on idle or dismiss (B5-13)", () => {
    expect(initialTabs.explorerCreate).toBeNull();
    const collecting = run([event({ kind: "explorerCreate", status: { phase: "collecting", count: 2, skipped: 1 } })]);
    expect(collecting.explorerCreate).toEqual({ phase: "collecting", count: 2, skipped: 1 });
    const creating = run([event({ kind: "explorerCreate", status: { phase: "creating", count: 2, skipped: 1 } })], collecting);
    expect(creating.explorerCreate).toEqual({ phase: "creating", count: 2, skipped: 1 });
    const done = run([event({ kind: "explorerCreate", status: { phase: "done", pages: 2, skipped: 1 } })], creating);
    expect(done.explorerCreate).toEqual({ phase: "done", pages: 2, skipped: 1 });
    expect(run([{ type: "dismissExplorerCreate" }], done).explorerCreate).toBeNull();
    const failed = run([event({ kind: "explorerCreate", status: { phase: "failed", code: "corrupted" } })], creating);
    expect(failed.explorerCreate).toEqual({ phase: "failed", code: "corrupted" });
    expect(run([event({ kind: "explorerCreate", status: { phase: "idle" } })], failed).explorerCreate).toBeNull();
  });
});
