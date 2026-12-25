// The form's scripts in the whole app (#908, ADR 0021), with a main process that adds two numbers
// up as the scripts of a form would: when the user is asked, what is sent, and what is kept.

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import App from "@/App";
import type { FormScriptsApi } from "@/features/forms/formScripts";
import type { FormsApi } from "@/features/forms/source";
import type { OpenApi } from "@/features/open/api";
import type { SavingApi } from "@/features/saving/api";
import type { EditingApi } from "@/features/thumbnails/api";
import type { RenderApi } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type {
  ChangedField,
  DocumentId,
  DocumentInfo,
  FieldEventArgs,
  FormField,
  FormScriptOutcome,
  FormScripts,
  OpenEvent,
  TabId,
} from "@/ipc/generated/contract";

const t = strings.forms.scripts;
const A = 4;
const B = 5;
const TOTAL = 6;
const NAME = 7;

const info = (doc: DocumentId, unsaved: boolean): DocumentInfo => ({
  doc,
  displayName: "form.pdf",
  pages: [{ widthPt: 612, heightPt: 792 }],
  hasOutline: false,
  hasForm: true,
  security: { findings: [{ kind: "javaScript", count: 3 }], scanComplete: true, remoteAddresses: [] },
  permissions: { copy: true, print: true, printHighQuality: true, modify: true, assemble: true, annotate: true, fillForms: true },
  unsaved,
  encrypted: false,
  canUndo: unsaved,
  canRedo: false,
  recovery: "none",
  passwordRemembered: false,
  passwordRecalled: false,
  sensitive: false,
  pageLabels: null,
  hiddenLayerCount: 0,
  hiddenLayersTruncated: false,
});

async function setup(found: Partial<FormScripts> = {}) {
  let emit: (event: OpenEvent) => void = () => {};
  const push = (event: OpenEvent) => act(() => emit(event));
  const values = new Map([
    [A, ""],
    [B, ""],
    [TOTAL, "0"],
    [NAME, "Jane"],
  ]);
  /** Formatted by a script, as `40.00` for `40`. */
  const shown = new Map<number, string>();
  const main = { doc: 9, unsaved: false };
  const opened = (tab: TabId = 1) => push({ kind: "opened", tab, info: info(main.doc, main.unsaved) });
  const changed = () => {
    main.doc += 1;
    main.unsaved = true;
    opened();
  };
  const fields = (): FormField[] =>
    [
      { id: A, label: "A" },
      { id: B, label: "B" },
      { id: TOTAL, label: "Total" },
      { id: NAME, label: "Name" },
    ].map(({ id, label }, index) => ({
      id,
      group: id,
      kind: "text",
      rect: { x0: 72, y0: 100 + 40 * index, x1: 300, y1: 124 + 40 * index },
      label,
      value: values.get(id)!,
      onValue: null,
      options: [],
      readOnly: id === TOTAL,
      required: false,
      multiline: false,
      password: false,
      editable: false,
      multiSelect: false,
      maxLen: null,
      hasScript: id !== NAME,
      shown: shown.get(id) ?? null,
    }));
  const api = {
    listen: vi.fn((listener: (event: OpenEvent) => void) => {
      emit = listener;
      return () => {};
    }),
    openDialog: vi.fn(() => Promise.resolve(true)),
    retry: vi.fn(() => Promise.resolve()),
    unlock: vi.fn(() => Promise.resolve({ notRemembered: null })),
    forgetPassword: vi.fn(() => Promise.resolve()),
    forgetAllPasswords: vi.fn(() => Promise.resolve(0)),
    rememberedPasswords: vi.fn(() => Promise.resolve({ count: 0, limit: 256 })),
    close: vi.fn(() => Promise.resolve()),
    setActive: vi.fn(() => Promise.resolve()),
  } satisfies OpenApi;
  const editingApi = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>((doc, edit) => {
      if (doc !== main.doc) return Promise.reject({ code: "unknownDocument", message: "" });
      if (edit.kind === "setFieldValue") values.set(edit.field, edit.value);
      changed();
      return Promise.resolve();
    }),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  } satisfies EditingApi;
  const savingApi = {
    save: vi.fn<SavingApi["save"]>(() => Promise.resolve({ incremental: false, redaction: null })),
    saveAs: vi.fn<SavingApi["saveAs"]>(() => Promise.resolve(null)),
    closeWindow: vi.fn<SavingApi["closeWindow"]>(() => Promise.resolve()),
    privacyExport: vi.fn<SavingApi["privacyExport"]>(() => Promise.resolve(true)),
    encryptCopy: vi.fn<SavingApi["encryptCopy"]>(() => Promise.resolve(true)),
    decryptCopy: vi.fn<SavingApi["decryptCopy"]>(() => Promise.resolve(true)),
    pageMarksCopy: vi.fn<SavingApi["pageMarksCopy"]>(() => Promise.resolve(true)),
    compressImages: vi.fn<SavingApi["compressImages"]>(() => Promise.resolve(null)),
  } satisfies SavingApi;
  const done = (changedFields: ChangedField[] = []): FormScriptOutcome => ({
    kind: "done",
    accepted: true,
    keystroke: null,
    changedFields,
    blockedActions: [],
  });
  const scripts = {
    get: vi.fn(() =>
      Promise.resolve<FormScripts>({ state: "off", fields: [A, B, TOTAL], calculates: true, ...found }),
    ),
    enable: vi.fn<FormScriptsApi["enable"]>(() => Promise.resolve(done())),
    runFieldEvent: vi.fn(({ doc, field, event }: FieldEventArgs): Promise<FormScriptOutcome> => {
      if (doc !== main.doc) return Promise.reject({ code: "unknownDocument", message: "" });
      values.set(field, event.value);
      const total = String(Number(values.get(A)) + Number(values.get(B)));
      values.set(TOTAL, total);
      shown.set(TOTAL, `${total}.00`);
      changed();
      return Promise.resolve(
        done([
          { page: 0, field, value: event.value, shown: null },
          { page: 0, field: TOTAL, value: total, shown: `${total}.00` },
        ]),
      );
    }),
  } satisfies FormScriptsApi;
  const formsApi = {
    getPageFields: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? fields() : [])),
    scripts,
  } satisfies FormsApi;
  const renderApi: RenderApi = { renderPage: () => new Promise(() => {}), cancel: () => Promise.resolve() };
  render(<App api={api} renderApi={renderApi} savingApi={savingApi} editingApi={editingApi} formsApi={formsApi} />);
  push({ kind: "opening", tab: 1, displayName: "form.pdf" });
  opened();
  /** jsdom has no layout: the pages are drawn once their area has a size. */
  const layOut = async () => {
    const canvas = screen.getByRole("main");
    Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
    Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
    act(() => canvas.dispatchEvent(new Event("scroll")));
    await screen.findByLabelText("A");
  };
  await layOut();
  await waitFor(() => expect(scripts.get).toHaveBeenCalledWith(9));
  const user = userEvent.setup();
  /** The boxes stay in the page behind the dialog, where only their labels find them. */
  const box = (label: string) => screen.getByLabelText<HTMLInputElement>(label);
  const question = () => screen.findByRole("dialog", { name: t.title });
  const answer = async (name: string) => {
    const dialog = await question();
    const button = within(dialog).getByRole("button", { name });
    // It ignores what comes at once: that was meant for the form.
    await waitFor(
      () => {
        fireEvent.click(button);
        expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      },
      { timeout: 3000, interval: 100 },
    );
  };
  const sent = () => editingApi.applyEdit.mock.calls.map(([, edit]) => edit.kind === "setFieldValue" && [edit.field, edit.value]);
  const ran = () => scripts.runFieldEvent.mock.calls.map(([{ field, event }]) => [field, event.value]);
  return { api, editingApi, savingApi, scripts, main, push, opened, changed, values, layOut, user, box, question, answer, sent, ran };
}

/** Long enough for the question to appear, had it been going to. */
const pause = (ms = 700) => act(() => new Promise((resolve) => setTimeout(resolve, ms)));

describe("asking before a form's scripts run (#908, ADR 0021)", () => {
  it("runs nothing when the document opens, and says that the scripts wait", async () => {
    const { scripts } = await setup();
    expect(await screen.findByText(strings.banner.formScriptsNotRun)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("asks when the user types in a field with scripts; 執行 goes on typing and updates the total", async () => {
    const { box, user, scripts, question, answer, ran, sent } = await setup();
    await user.type(box("A"), "1");
    const dialog = await question();
    expect(dialog).toHaveAccessibleDescription(
      "這份表單有自動計算的腳本。要在沙盒中執行嗎？它只能讀寫這份表單的欄位。",
    );
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "不要" })).toHaveFocus());
    expect(scripts.enable).not.toHaveBeenCalled();
    await answer("執行");
    expect(scripts.enable).toHaveBeenCalledExactlyOnceWith(9);
    // What was typed is still there, was not sent, and the box has the focus again.
    await waitFor(() => expect(box("A")).toHaveFocus());
    expect(box("A")).toHaveValue("1");
    expect(ran()).toEqual([]);
    await user.keyboard("5{Tab}");
    await waitFor(() => expect(box("Total")).toHaveValue("15.00"));
    await user.keyboard("25{Tab}");
    await waitFor(() => expect(box("Total")).toHaveValue("40.00"));
    expect(ran()).toEqual([
      [A, "15"],
      [B, "25"],
    ]);
    // Never both: the main process has put the values in the document.
    expect(sent()).toEqual([]);
    expect(screen.getByText(/除了你同意在沙盒中執行的表單腳本/)).toBeInTheDocument();
  });

  it("fills in the value alone after 不要, and does not ask again", async () => {
    const { box, user, scripts, answer, sent } = await setup();
    await user.type(box("A"), "1");
    await answer("不要");
    await waitFor(() => expect(box("A")).toHaveFocus());
    expect(sent()).toEqual([]);
    await user.keyboard("5{Tab}25{Tab}");
    await waitFor(() =>
      expect(sent()).toEqual([
        [A, "15"],
        [B, "25"],
      ]),
    );
    await pause();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(box("Total")).toHaveValue("0");
    expect(scripts.enable).not.toHaveBeenCalled();
    expect(scripts.runFieldEvent).not.toHaveBeenCalled();
  });

  it("takes Escape as 不要", async () => {
    const { box, user, scripts, question } = await setup();
    await user.type(box("A"), "1");
    await question();
    await pause();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await waitFor(() => expect(box("A")).toHaveFocus());
    expect(box("A")).toHaveValue("1");
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("asks when the user leaves a field with scripts without typing", async () => {
    const { box, user, question, scripts, answer, sent } = await setup();
    await user.click(box("A"));
    await user.tab();
    await question();
    await answer("執行");
    expect(scripts.enable).toHaveBeenCalledTimes(1);
    expect(sent()).toEqual([]);
  });

  it("does not ask for a field without scripts of its own", async () => {
    const { box, user, sent } = await setup();
    await user.type(box("Name"), "!");
    act(() => box("Name").blur());
    await waitFor(() => expect(sent()).toEqual([[NAME, "Jane!"]]));
    await pause();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("never asks when the scripts are over 1 MB, and says why", async () => {
    const { box, user, sent } = await setup({ state: "tooLarge", fields: [] });
    expect(await screen.findByText(t.notices.tooLarge)).toBeInTheDocument();
    await user.type(box("A"), "1{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "1"]]));
    await pause();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("waits until fast typing and tabbing pause, and loses nothing of it", async () => {
    const { box, user, question, answer, ran, sent } = await setup();
    await user.click(box("A"));
    await user.keyboard("15{Tab}2");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await question();
    expect(box("A")).toHaveValue("15");
    expect(box("B")).toHaveValue("2");
    expect(sent()).toEqual([]);
    await answer("執行");
    await waitFor(() => expect(box("B")).toHaveFocus());
    await waitFor(() => expect(ran()).toEqual([[A, "15"]]));
    await user.keyboard("5{Tab}");
    await waitFor(() => expect(box("Total")).toHaveValue("40.00"));
  });

  it.each([
    ["Enter", "{Enter}"],
    ["Space", " "],
    ["Escape", "{Escape}"],
  ])("does not take %s that was on its way as an answer", async (_name, key) => {
    const { box, user, question, scripts } = await setup();
    await user.type(box("A"), "1");
    const dialog = await question();
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "不要" })).toHaveFocus());
    await user.keyboard(key);
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    // After a pause the same key is an answer.
    await pause();
    await user.keyboard(key);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("gives the scripts one value after the other, each with the document the last one made", async () => {
    const { box, user, scripts, changed, ran } = await setup({ state: "on" });
    let finish!: () => void;
    scripts.runFieldEvent.mockImplementationOnce(
      ({ field, event }) =>
        new Promise((resolve) => {
          finish = () => {
            changed();
            resolve({
              kind: "done",
              accepted: true,
              keystroke: null,
              changedFields: [{ page: 0, field, value: event.value, shown: null }],
              blockedActions: ["alert"],
            });
          };
        }),
    );
    await user.click(box("A"));
    await user.keyboard("15{Tab}25{Tab}");
    await pause(50);
    expect(ran()).toEqual([[A, "15"]]);
    finish();
    await waitFor(() => expect(ran()).toHaveLength(2));
    expect(scripts.runFieldEvent.mock.calls.map(([{ doc }]) => doc)).toEqual([9, 10]);
    expect(await screen.findByText("表單的腳本想要顯示訊息，已封鎖。")).toBeInTheDocument();
  });

  it("saves only after the question was answered, and with the value", async () => {
    const { box, user, savingApi, question, answer, main } = await setup();
    await user.type(box("A"), "15");
    await user.keyboard("{Control>}s{/Control}");
    await question();
    expect(savingApi.save).not.toHaveBeenCalled();
    await answer("執行");
    await waitFor(() => expect(savingApi.save).toHaveBeenCalledWith(main.doc));
    expect(main.doc).toBe(10);
  });

  it("turns the scripts of the current document on when an undo replaced it in the meantime", async () => {
    const { box, user, scripts, changed, question, answer } = await setup();
    await user.type(box("A"), "1");
    await question();
    changed();
    await answer("執行");
    await waitFor(() => expect(scripts.enable).toHaveBeenCalledExactlyOnceWith(10));
  });

  it("holds up no other tab when the tab is closed while the question is open", async () => {
    const { box, user, push, question, editingApi, savingApi, api, scripts } = await setup();
    await user.type(box("A"), "1");
    await question();
    push({ kind: "opened", tab: 2, info: { ...info(50, true), displayName: "other.pdf" } });
    fireEvent.click(screen.getByLabelText(strings.tabs.close("form.pdf")));
    // Closing waits for the edits on their way, and those for the answer: the tab goes first here.
    push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t.title })).not.toBeInTheDocument());
    await waitFor(() => expect(api.close).toHaveBeenCalledWith(1));
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(savingApi.save).toHaveBeenCalledWith(50));
    expect(scripts.enable).not.toHaveBeenCalled();
    expect(editingApi.applyEdit).not.toHaveBeenCalled();
  });
});

describe("when scripts do not go as hoped (#908)", () => {
  it.each([
    ["ran too long", { kind: "stopped", reason: "timeout" }, "表單的腳本執行太久，已停止"],
    ["ended the worker", { kind: "stopped", reason: "workerFailed" }, t.notices.failed],
    ["were off already", { kind: "notEnabled" }, t.notices.failed],
  ] satisfies [string, FormScriptOutcome, string][])(
    "keeps the value without them when they %s, says so and does not use them again",
    async (_why, outcome, notice) => {
      const { box, user, scripts, sent } = await setup({ state: "on" });
      scripts.runFieldEvent.mockResolvedValue(outcome);
      await user.type(box("A"), "15{Tab}");
      expect(await screen.findByText(notice)).toBeInTheDocument();
      await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
      await user.type(box("B"), "25{Tab}");
      await waitFor(() => expect(sent()).toHaveLength(2));
      await pause();
      expect(scripts.runFieldEvent).toHaveBeenCalledTimes(1);
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      await user.click(screen.getByRole("button", { name: t.dismiss }));
      expect(screen.queryByText(notice)).not.toBeInTheDocument();
    },
  );

  it.each(["before", "after"])(
    "keeps the notice and the value for a file that needs its password again, asked for %s the answer",
    async (when) => {
      const { box, user, scripts, main, push, opened, layOut, sent } = await setup({ state: "on" });
      const lose = () => {
        main.doc = 30;
        push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
      };
      scripts.runFieldEvent.mockImplementation(() => {
        if (when === "before") lose();
        else {
          main.doc = 30;
          setTimeout(lose, 1200);
        }
        return Promise.resolve({ kind: "stopped", reason: "timeout" });
      });
      await user.type(box("A"), "15{Tab}");
      await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument(), { timeout: 3000 });
      scripts.get.mockResolvedValue({ state: "off", fields: [A, B, TOTAL], calculates: true });
      push({ kind: "opening", tab: 1, displayName: "form.pdf" });
      opened();
      await layOut();
      await waitFor(() => expect(box("A")).toHaveValue("15"));
      expect(sent().at(-1)).toEqual([A, "15"]);
      expect(screen.getByText("表單的腳本執行太久，已停止")).toBeInTheDocument();
      await user.type(box("B"), "1{Tab}");
      await pause();
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      expect(scripts.enable).not.toHaveBeenCalled();
    },
  );

  it("keeps the value when the file was opened again under another id", async () => {
    const { box, user, scripts, main, opened, values } = await setup({ state: "on" });
    scripts.runFieldEvent.mockImplementation(() => {
      main.doc = 30;
      setTimeout(opened, 50);
      return Promise.resolve({ kind: "stopped", reason: "timeout" });
    });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(values.get(A)).toBe("15"));
    expect(screen.getByText("表單的腳本執行太久，已停止")).toBeInTheDocument();
  });

  it("goes back to the old value, and says so, when a script refuses the new one", async () => {
    const { box, user, scripts, sent } = await setup({ state: "on" });
    scripts.runFieldEvent.mockResolvedValue({
      kind: "done",
      accepted: false,
      keystroke: null,
      changedFields: [],
      blockedActions: [],
    });
    await user.type(box("Name"), "!{Tab}");
    expect(await screen.findByText(t.refused)).toBeInTheDocument();
    expect(box("Name")).toHaveValue("Jane");
    expect(sent()).toEqual([]);
  });

  it("shows what the document has when a script put the old value back", async () => {
    const { box, user, scripts } = await setup({ state: "on" });
    scripts.runFieldEvent.mockResolvedValue({
      kind: "done",
      accepted: true,
      keystroke: null,
      changedFields: [],
      blockedActions: [],
    });
    await user.type(box("Name"), "!{Tab}");
    await waitFor(() => expect(box("Name")).toHaveValue("Jane"));
  });

  it("fills in the value alone when scripts want to change too many fields, and goes on using them", async () => {
    const { box, user, scripts, sent, ran } = await setup({ state: "on" });
    scripts.runFieldEvent.mockResolvedValueOnce({ kind: "tooManyChanges", blockedActions: [] });
    await user.type(box("A"), "15{Tab}");
    expect(await screen.findByText(t.tooManyChanges)).toBeInTheDocument();
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    await user.type(box("B"), "25{Tab}");
    await waitFor(() => expect(ran()).toHaveLength(2));
  });
});
