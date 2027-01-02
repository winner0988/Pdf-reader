// The form's scripts in the whole app (#908, ADR 0045), with a main process that adds two numbers
// up as the scripts of a form would: when they are offered, what is sent, and what is kept.

import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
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
const AGREE = 8;
const COLOUR = 9;
const SIZE = 10;
const SHAPE = 11;
const UNIT = 12;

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

async function setup(found: Partial<FormScripts> = {}, document: Partial<DocumentInfo> = {}) {
  let emit: (event: OpenEvent) => void = () => {};
  const push = (event: OpenEvent) => act(() => emit(event));
  const values = new Map([
    [A, ""],
    [B, ""],
    [TOTAL, "0"],
    [NAME, "Jane"],
    [AGREE, "Off"],
    [COLOUR, "Off"],
    [SIZE, "s"],
    [SHAPE, "s"],
    [UNIT, ""],
  ]);
  /** Formatted by a script, as `40.00` for `40`. */
  const shown = new Map<number, string>();
  const main = { doc: 9, unsaved: false };
  const opened = (tab: TabId = 1) => push({ kind: "opened", tab, info: { ...info(main.doc, main.unsaved), ...document } });
  const changed = () => {
    main.doc += 1;
    main.unsaved = true;
    opened();
  };
  const options = [
    { value: "s", label: "Small" },
    { value: "l", label: "Large" },
  ];
  const described: (Pick<FormField, "id" | "label"> & Partial<FormField>)[] = [
    { id: A, label: "A" },
    { id: B, label: "B" },
    { id: TOTAL, label: "Total" },
    { id: NAME, label: "Name" },
    { id: AGREE, label: "Agree", kind: "checkbox", onValue: "Yes" },
    { id: COLOUR, label: "Colour", kind: "radio", onValue: "Red" },
    { id: SIZE, label: "Size", kind: "combo", options },
    { id: SHAPE, label: "Shape", kind: "list", options },
    { id: UNIT, label: "Unit", kind: "combo", options, editable: true },
  ];
  const fields = (): FormField[] =>
    described.map(({ id, label, kind = "text", onValue = null, options = [], editable = false }, index) => ({
      id,
      group: id,
      kind,
      rect: { x0: 72, y0: 100 + 40 * index, x1: 300, y1: 124 + 40 * index },
      label,
      value: values.get(id)!,
      onValue,
      options,
      readOnly: id === TOTAL,
      required: false,
      multiline: false,
      password: false,
      editable,
      multiSelect: false,
      maxLen: null,
      hasScript: id < NAME,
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
    // Adds up what was filled in before, as the main process does in the order of /CO.
    enable: vi.fn<FormScriptsApi["enable"]>((doc) => {
      if (doc !== main.doc) return Promise.reject({ code: "unknownDocument", message: "" });
      const total = String(Number(values.get(A)) + Number(values.get(B)));
      if (total === values.get(TOTAL)) return Promise.resolve(done());
      values.set(TOTAL, total);
      changed();
      return Promise.resolve(done([{ page: 0, field: TOTAL, value: total, shown: null }]));
    }),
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
  if (document.permissions?.fillForms !== false) await waitFor(() => expect(scripts.get).toHaveBeenCalledWith(9));
  const user = userEvent.setup();
  const box = (label: string) => screen.getByLabelText<HTMLInputElement>(label);
  const bar = () => screen.queryByRole("region", { name: t.barLabel });
  /** Turns the scripts on from the status bar, before anything is filled in. */
  const turnOn = async () => {
    await user.click(await screen.findByRole("button", { name: t.entryTurnOn }));
    await screen.findByText(t.entry.on);
  };
  const sent = () => editingApi.applyEdit.mock.calls.map(([, edit]) => edit.kind === "setFieldValue" && [edit.field, edit.value]);
  const ran = () => scripts.runFieldEvent.mock.calls.map(([{ field, event }]) => [field, event.value]);
  return { api, editingApi, savingApi, formsApi, scripts, main, push, opened, changed, values, shown, layOut, user, box, bar, turnOn, sent, ran };
}

/** Long enough for the bar to appear, had it been going to. */
const pause = (ms = 100) => {
  const end = Date.now() + ms;
  return waitFor(() => expect(Date.now()).toBeGreaterThanOrEqual(end), { timeout: ms + 1000 });
};
const press = (user: ReturnType<typeof userEvent.setup>, name: string) =>
  user.click(screen.getByRole("button", { name }));

describe("offering to turn a form's scripts on (#908, ADR 0045)", () => {
  it("runs nothing when the document opens, and shows no bar, only the entry", async () => {
    const { scripts, bar } = await setup();
    expect(await screen.findByText(strings.banner.formScriptsNotRun)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: t.entryTurnOn })).toBeInTheDocument();
    expect(bar()).not.toBeInTheDocument();
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("appears at the first change of a field without scripts, and typing goes on in it", async () => {
    const { box, bar, user, scripts, sent, ran } = await setup();
    await user.click(box("Name"));
    await user.keyboard("!");
    expect(bar()).toHaveTextContent(t.offer.calculates);
    expect(box("Name")).toHaveFocus();
    // Neither Enter nor Space, meant for the form, presses a button of the bar.
    await user.keyboard(" ok{Enter}");
    await waitFor(() => expect(sent()).toEqual([[NAME, "Jane! ok"]]));
    expect(bar()).toBeInTheDocument();
    expect(ran()).toEqual([]);
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("is announced: its text goes into a live region that was there before", async () => {
    const { box, user } = await setup();
    const before = screen.getAllByRole("status");
    await user.type(box("A"), "1");
    const said = screen.getByText(t.offer.calculates);
    expect(said).toHaveAttribute("role", "status");
    expect(before).toContain(said);
  });

  it("does not appear when the user only goes through the fields, or opens a list", async () => {
    const { box, bar, user, sent } = await setup();
    await user.click(box("A"));
    for (let i = 0; i < 7; i += 1) await user.tab();
    await user.click(box("Size"));
    await user.keyboard("{Escape}");
    await pause();
    expect(bar()).not.toBeInTheDocument();
    expect(sent()).toEqual([]);
  });

  it.each([
    ["a check box", "Agree", AGREE, "Yes"],
    ["a radio button", "Colour：Red", COLOUR, "Red"],
    ["a drop-down list", "Size", SIZE, "l"],
    ["a list box", "Shape", SHAPE, "l"],
    ["a drop-down list that can be typed in", "Unit", UNIT, "kg"],
  ])("appears when the user changes %s", async (_what, label, id, value) => {
    const { box, bar, user, sent } = await setup();
    if (id === SIZE || id === SHAPE) await user.selectOptions(box(label), value);
    else if (id === UNIT) await user.type(box(label), value);
    else await user.click(box(label));
    if (id === UNIT) {
      expect(sent()).toEqual([]);
      act(() => box(label).blur());
    }
    expect(bar()).toBeInTheDocument();
    await waitFor(() => expect(sent()).toEqual([[id, value]]));
  });

  it("appears only for a field with scripts when none calculates, and says what they are for", async () => {
    const { box, bar, user } = await setup({ calculates: false });
    await user.type(box("Name"), "!{Tab}");
    await user.click(box("Agree"));
    await pause();
    expect(bar()).not.toBeInTheDocument();
    await user.type(box("A"), "1");
    expect(bar()).toHaveTextContent(t.offer.formats);
  });

  it("offers nothing for a form without field scripts, such as one with only the document's own", async () => {
    const { box, bar, user } = await setup({ state: "none", fields: [], calculates: false });
    await user.type(box("Name"), "!{Tab}");
    await pause();
    expect(bar()).not.toBeInTheDocument();
    expect(screen.queryByTestId("form-scripts-entry")).not.toBeInTheDocument();
  });

  it("保持停用 can be taken back: a name, then the amounts, then the right total", async () => {
    const { box, bar, user, scripts, sent, ran } = await setup();
    await user.type(box("Name"), "!");
    await press(user, "保持停用");
    expect(bar()).not.toBeInTheDocument();
    expect(box("Name")).toHaveFocus();
    await user.type(box("A"), "15{Tab}");
    await user.type(box("B"), "25{Tab}");
    await waitFor(() => expect(sent()).toHaveLength(3));
    await pause();
    expect(bar()).not.toBeInTheDocument();
    expect(box("Total")).toHaveValue("0");
    expect(scripts.enable).not.toHaveBeenCalled();

    await press(user, "啟用表單腳本");
    await waitFor(() => expect(box("Total")).toHaveValue("40"));
    expect(ran()).toEqual([]);
    expect(screen.getByText(/除了你啟用、在沙盒中執行的表單腳本/)).toBeInTheDocument();
  });

  it("can be turned off again: what was calculated stays, and later values are only filled in", async () => {
    const { box, bar, user, sent, ran, turnOn } = await setup();
    await turnOn();
    // On: values go to the scripts, and never to the document as well.
    await user.type(box("B"), "5{Tab}");
    await waitFor(() => expect(box("Total")).toHaveValue("5.00"));
    expect(ran()).toEqual([[B, "5"]]);
    expect(sent()).toEqual([]);
    await press(user, "停用表單腳本");
    await user.type(box("A"), "1{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "1"]]));
    expect(ran()).toHaveLength(1);
    expect(box("Total")).toHaveValue("5.00");
    expect(bar()).not.toBeInTheDocument();
  });

  it("sends a value once when the user is back in the box before the document has it", async () => {
    const { box, user, editingApi, sent, changed, values } = await setup();
    let finish!: () => void;
    editingApi.applyEdit.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    await user.type(box("Name"), "!");
    await press(user, "保持停用");
    expect(box("Name")).toHaveFocus();
    await user.tab();
    act(() => {
      values.set(NAME, "Jane!");
      changed();
      finish();
    });
    await pause();
    expect(sent()).toEqual([[NAME, "Jane!"]]);
  });

  it("shows the old value again after an undo, and does not send the undone one", async () => {
    const { box, user, sent, changed, values } = await setup();
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    await pause();
    act(() => {
      values.set(A, "");
      changed();
    });
    await waitFor(() => expect(box("A")).toHaveValue(""));
    await user.click(box("A"));
    await user.tab();
    expect(sent()).toHaveLength(1);
  });

  it("啟用 takes in the value being typed once, and gives the field the focus back", async () => {
    const { box, bar, user, scripts, sent, ran } = await setup();
    await user.type(box("A"), "15");
    await press(user, "啟用");
    expect(bar()).not.toBeInTheDocument();
    await waitFor(() => expect(box("Total")).toHaveValue("15"));
    expect(sent()).toEqual([[A, "15"]]);
    expect(ran()).toEqual([]);
    expect(scripts.enable).toHaveBeenCalledExactlyOnceWith(10);
    expect(box("A")).toHaveFocus();
  });

  it("neither loses nor repeats values on their way when the user turns the scripts on", async () => {
    const { box, user, scripts, editingApi, changed, values, sent, ran } = await setup();
    let finish!: () => void;
    editingApi.applyEdit.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = () => {
            values.set(A, "15");
            changed();
            resolve();
          };
        }),
    );
    await user.type(box("A"), "15{Tab}");
    await press(user, "啟用");
    expect(scripts.enable).not.toHaveBeenCalled();
    // Typed while the scripts are still being turned on: it waits for them.
    await user.type(box("B"), "25{Tab}");
    act(() => finish());
    await waitFor(() => expect(box("Total")).toHaveValue("40.00"));
    expect(sent()).toEqual([[A, "15"]]);
    expect(ran()).toEqual([[B, "25"]]);
    expect(scripts.enable).toHaveBeenCalledTimes(1);
  });

  it("can be reached with F6 and used with the keyboard", async () => {
    const { box, bar, user, scripts } = await setup();
    await user.type(box("A"), "1");
    for (let i = 0; i < 6 && !bar()!.contains(document.activeElement); i += 1) await user.keyboard("{F6}");
    expect(screen.getByRole("button", { name: "啟用" })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: "保持停用" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(bar()).not.toBeInTheDocument();
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("saves without waiting for a choice", async () => {
    const { box, bar, user, savingApi, main, sent } = await setup();
    await user.type(box("A"), "15");
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(savingApi.save).toHaveBeenCalledWith(main.doc));
    expect(sent()).toEqual([[A, "15"]]);
    expect(bar()).toBeInTheDocument();
  });

  it("belongs to its tab, which can be closed while it shows", async () => {
    const { box, bar, user, push, api, savingApi, scripts } = await setup();
    await user.type(box("A"), "1{Tab}");
    push({ kind: "opening", tab: 2, displayName: "other.pdf" });
    push({ kind: "opened", tab: 2, info: { ...info(50, true), displayName: "other.pdf", hasForm: false } });
    await waitFor(() => expect(bar()).not.toBeInTheDocument());
    push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
    fireEvent.click(screen.getByLabelText(strings.tabs.close("form.pdf")));
    await waitFor(() => expect(api.close).toHaveBeenCalledWith(1));
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(savingApi.save).toHaveBeenCalledWith(50));
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("never offers scripts over 1 MB, and says why at the first change", async () => {
    const { box, bar, user, sent } = await setup({ state: "tooLarge", fields: [], calculates: false });
    expect(bar()).not.toBeInTheDocument();
    await user.type(box("A"), "1{Tab}");
    expect(bar()).toHaveTextContent(t.notices.tooLarge);
    expect(screen.queryByRole("button", { name: t.turnOn })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t.entryTurnOn })).not.toBeInTheDocument();
    await waitFor(() => expect(sent()).toEqual([[A, "1"]]));
  });
});

/** Holds the next edit back until `finish` is called; then it is made. */
function holdEdit({ editingApi, values, changed }: Awaited<ReturnType<typeof setup>>) {
  let finish!: () => void;
  const held = new Promise<void>((resolve) => (finish = resolve));
  editingApi.applyEdit.mockImplementationOnce(async (_doc, edit) => {
    await held;
    if (edit.kind === "setFieldValue") values.set(edit.field, edit.value);
    changed();
  });
  return () => act(() => finish());
}

describe("typing on while a value is on its way (#908)", () => {
  it.each([
    ["啟用", 1],
    ["保持停用", 0],
  ])("keeps what is typed after %s, and sends it when the user leaves", async (button, enabled) => {
    const app = await setup();
    const { box, user, scripts, values, sent, ran } = app;
    const finish = holdEdit(app);
    await user.type(box("A"), "15");
    await press(user, button);
    expect(box("A")).toHaveFocus();
    await user.keyboard("0");
    finish();
    await waitFor(() => expect(values.get(A)).toBe("15"));
    await waitFor(() => expect(scripts.enable).toHaveBeenCalledTimes(enabled));
    await pause();
    expect(box("A")).toHaveValue("150");
    await user.keyboard("7{Tab}");
    await waitFor(() => expect(values.get(A)).toBe("1507"));
    expect([...sent(), ...ran()]).toEqual([
      [A, "15"],
      [A, "1507"],
    ]);
    await pause();
    expect(box("A")).toHaveValue("1507");
  });

  it("keeps it after Enter and a click back into the box, in a form without scripts", async () => {
    const app = await setup({ state: "none", fields: [], calculates: false });
    const { box, user, values } = app;
    const finish = holdEdit(app);
    await user.type(box("A"), "15{Enter}");
    await user.click(box("A"));
    await user.keyboard("0");
    finish();
    await waitFor(() => expect(values.get(A)).toBe("15"));
    await pause();
    expect(box("A")).toHaveValue("150");
    await user.tab();
    await waitFor(() => expect(values.get(A)).toBe("150"));
  });

  it("sends a second value while the first is on its way, even the one the field had before", async () => {
    const app = await setup();
    const { box, user, sent, values } = app;
    const finish = holdEdit(app);
    await user.type(box("Name"), "!{Enter}");
    await user.type(box("Name"), "{Backspace}{Enter}");
    expect(box("Name")).toHaveValue("Jane");
    finish();
    await waitFor(() => expect(sent()).toEqual([[NAME, "Jane!"], [NAME, "Jane"]]));
    await waitFor(() => expect(values.get(NAME)).toBe("Jane"));
    await pause();
    expect(box("Name")).toHaveValue("Jane");
  });

  it("shows the later value all the time while an earlier one and its own are answered", async () => {
    const app = await setup();
    const { box, user, formsApi, values } = app;
    const finishFirst = holdEdit(app);
    await user.type(box("Name"), "!{Enter}");
    const finishSecond = holdEdit(app);
    await user.type(box("Name"), "?{Enter}");
    finishFirst();
    await waitFor(() => expect(values.get(NAME)).toBe("Jane!"));
    await pause();
    expect(box("Name")).toHaveValue("Jane!?");
    // The list of the document that has the value takes its time.
    const list = formsApi.getPageFields.getMockImplementation()!;
    let answer!: () => void;
    const held = new Promise<void>((resolve) => (answer = resolve));
    formsApi.getPageFields.mockImplementation((doc, page) => held.then(() => list(doc, page)));
    finishSecond();
    await waitFor(() => expect(values.get(NAME)).toBe("Jane!?"));
    await pause();
    expect(box("Name")).toHaveValue("Jane!?");
    act(() => answer());
    await pause();
    expect(box("Name")).toHaveValue("Jane!?");
  });

  it.each(["is refused", "cannot be put in"])("only drops the value that %s, not what is typed since", async (how) => {
    const { box, user, scripts, editingApi, values, turnOn } = await setup();
    await turnOn();
    let answer!: () => void;
    const held = new Promise<void>((resolve) => (answer = resolve));
    scripts.runFieldEvent.mockImplementationOnce(async () => {
      await held;
      if (how === "is refused") return { kind: "done", accepted: false, keystroke: null, changedFields: [], blockedActions: [] };
      throw { code: "internal", message: "" };
    });
    if (how !== "is refused") editingApi.applyEdit.mockRejectedValueOnce({ code: "internal", message: "" });
    await user.type(box("Name"), "!{Enter}");
    await user.click(box("Name"));
    await user.keyboard("?");
    act(() => answer());
    expect(await screen.findByText(how === "is refused" ? t.refused : strings.forms.failed)).toBeInTheDocument();
    expect(box("Name")).toHaveValue("Jane!?");
    await user.tab();
    await waitFor(() => expect(values.get(NAME)).toBe("Jane!?"));
  });

  it("keeps it when a script writes to the field; a field without unsent text shows the script's value", async () => {
    const { box, user, scripts, values, changed, turnOn } = await setup();
    await turnOn();
    let answer!: () => void;
    const held = new Promise<void>((resolve) => (answer = resolve));
    scripts.runFieldEvent.mockImplementationOnce(async ({ field, event }) => {
      await held;
      values.set(field, event.value);
      values.set(B, "99");
      values.set(NAME, "Joe");
      changed();
      return { kind: "done", accepted: true, keystroke: null, changedFields: [{ page: 0, field, value: event.value, shown: null }], blockedActions: [] };
    });
    await user.click(box("A"));
    await user.keyboard("15{Tab}25");
    act(() => answer());
    await waitFor(() => expect(box("Name")).toHaveValue("Joe"));
    expect(box("B")).toHaveValue("25");
    await user.tab();
    await waitFor(() => expect(box("Total")).toHaveValue("40.00"));
    expect(values.get(B)).toBe("25");
  });

  it("shows the script's value in the field the user is in, but has not typed in", async () => {
    const { box, user, values, changed } = await setup();
    await user.click(box("B"));
    values.set(B, "99");
    changed();
    await waitFor(() => expect(box("B")).toHaveValue("99"));
    expect(box("B")).toHaveFocus();
  });
});

describe("turning them on without success (#908)", () => {
  it.each([
    ["they want to change too many fields", t.notices.tooManyChanges],
    ["a limit is reached", t.notices.limitExceeded],
  ])("says so when %s, and is off", async (why, notice) => {
    const { box, user, scripts, sent, ran } = await setup();
    if (why === "a limit is reached") scripts.enable.mockRejectedValue({ code: "limitExceeded", message: "" });
    else scripts.enable.mockResolvedValue({ kind: "tooManyChanges", blockedActions: ["alert"] });
    await press(user, t.entryTurnOn);
    expect(await screen.findByText(notice)).toBeInTheDocument();
    expect(screen.getByText(t.entry.off)).toBeInTheDocument();
    expect(notice).not.toMatch(/再試/);
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    expect(ran()).toEqual([]);
    expect(screen.queryByText(t.notices.lost)).not.toBeInTheDocument();
  });
});

describe("with the form's scripts on (#908)", () => {
  it("is announced, and so is that they are off again", async () => {
    const { user, turnOn } = await setup();
    await turnOn();
    const said = screen.getByText(t.entry.on);
    expect(said).toHaveAttribute("role", "status");
    await press(user, t.entryTurnOff);
    expect(said).toHaveTextContent(t.entry.off);
  });

  it("the details do not say of stopped scripts that they never run", async () => {
    const { box, user, scripts, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockResolvedValue({ kind: "stopped", reason: "timeout" });
    await user.type(box("A"), "15{Tab}");
    await screen.findByText(t.notices.timedOut);
    await press(user, strings.banner.details);
    expect(screen.getByText(strings.banner.detailsNoteFormScriptsStopped)).toBeInTheDocument();
    expect(screen.queryByText(strings.banner.detailsNote)).not.toBeInTheDocument();
  });

  it("puts the value in without them when they could not be asked, and says that they are off", async () => {
    const { box, user, scripts, sent, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockRejectedValueOnce({ code: "workerCrashed", message: "" });
    await user.type(box("A"), "15{Tab}");
    expect(await screen.findByText(t.notices.notRun)).toBeInTheDocument();
    expect(sent()).toEqual([[A, "15"]]);
    expect(box("A")).toHaveValue("15");
    expect(screen.getByRole("button", { name: t.entryTurnOn })).toBeInTheDocument();
  });

  it.each(["unknownDocument", "encrypted", "workerCrashed", "internal"])(
    "keeps the value for the unlock when the call fails with %s and the file needs its password",
    async (code) => {
      const { box, user, scripts, main, push, opened, layOut, values, turnOn } = await setup();
      await turnOn();
      scripts.runFieldEvent.mockImplementation(() => {
        main.doc = 30;
        push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
        return Promise.reject({ code, message: "" });
      });
      await user.type(box("A"), "15{Tab}");
      await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument());
      push({ kind: "opening", tab: 1, displayName: "form.pdf" });
      opened();
      await layOut();
      await waitFor(() => expect(values.get(A)).toBe("15"), { timeout: 3000 });
      expect(screen.queryByText(strings.forms.failed)).not.toBeInTheDocument();
    },
  );

  it("warns at the password prompt that what was typed is lost on cancel, and keeps no password", async () => {
    const { box, user, scripts, main, push, opened, layOut, values, turnOn } = await setup();
    await turnOn();
    const asking = { kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false } as const;
    scripts.runFieldEvent.mockImplementation(() => {
      main.doc = 30;
      push(asking);
      return Promise.resolve({ kind: "stopped", reason: "timeout" });
    });
    await user.type(box("A"), "15{Tab}");
    expect(await screen.findByText(strings.password.valuesWaiting)).toBeInTheDocument();
    const password = screen.getByLabelText(strings.password.label);
    await user.type(password, "secret{Enter}");
    expect(password).toHaveValue("");
    push({ kind: "opening", tab: 1, displayName: "form.pdf" });
    push({ ...asking, wrong: true });
    expect(screen.getByLabelText(strings.password.label)).toHaveValue("");
    expect(screen.getByText(strings.password.valuesWaiting)).toBeInTheDocument();
    push({ kind: "opening", tab: 1, displayName: "form.pdf" });
    opened();
    await layOut();
    await waitFor(() => expect(values.get(A)).toBe("15"));
    // Nothing waits the next time.
    push(asking);
    expect(await screen.findByLabelText(strings.password.label)).toHaveValue("");
    await waitFor(() => expect(screen.queryByText(strings.password.valuesWaiting)).not.toBeInTheDocument());
    await user.type(screen.getByLabelText(strings.password.label), "secret");
    await user.click(screen.getByRole("button", { name: strings.password.cancel }));
    await waitFor(() => expect(screen.queryByLabelText(strings.password.label)).not.toBeInTheDocument());
  });

  it("waits with the kept value until the user answered whether to restore earlier changes", async () => {
    const { box, user, scripts, main, push, opened, layOut, values, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockImplementation(() => {
      main.doc = 30;
      push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
      return Promise.resolve({ kind: "stopped", reason: "timeout" });
    });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument());
    push({ kind: "opening", tab: 1, displayName: "form.pdf" });
    push({ kind: "opened", tab: 1, info: { ...info(30, false), recovery: "available" } });
    await layOut();
    await pause();
    expect(values.get(A)).toBe("");
    opened();
    await waitFor(() => expect(values.get(A)).toBe("15"));
  });

  it("keeps the value until the file is open again when the prompt for its password comes late", async () => {
    const { box, user, scripts, editingApi, main, push, opened, layOut, values, turnOn } = await setup();
    await turnOn();
    // The main process has lost the file, but the page has not heard of it yet.
    main.doc = 30;
    scripts.runFieldEvent.mockResolvedValue({ kind: "stopped", reason: "timeout" });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(editingApi.applyEdit).toHaveBeenCalled());
    await pause(1200);
    push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
    expect(await screen.findByText(strings.password.valuesWaiting)).toBeInTheDocument();
    push({ kind: "opening", tab: 1, displayName: "form.pdf" });
    opened();
    await layOut();
    await waitFor(() => expect(values.get(A)).toBe("15"));
    expect(editingApi.applyEdit.mock.calls.map(([doc]) => doc)).toEqual([9, 30]);
  });

  it("gives the scripts what is being typed in a field that goes away while the file is open (#996)", async () => {
    const { box, user, formsApi, changed, sent, ran, turnOn } = await setup();
    await turnOn();
    await user.type(box("A"), "15");
    formsApi.getPageFields.mockResolvedValue([]);
    changed();
    await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument());
    await pause();
    expect(ran()).toEqual([[A, "15"]]);
    expect(sent()).toEqual([]);
  });

  it("does not send what is being typed with the scripts off when the file goes", async () => {
    const { box, user, main, push, sent } = await setup();
    await user.type(box("A"), "15");
    main.doc = 30;
    push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
    await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument());
    await pause();
    expect(sent()).toEqual([]);
    expect(screen.queryByText(strings.forms.failed)).not.toBeInTheDocument();
  });

  it("asks nothing about scripts when the form may not be filled in", async () => {
    const { bar, scripts } = await setup({}, { permissions: { ...info(9, false).permissions, fillForms: false } });
    await pause();
    expect(scripts.get).not.toHaveBeenCalled();
    expect(bar()).not.toBeInTheDocument();
    expect(screen.queryByTestId("form-scripts-entry")).not.toBeInTheDocument();
  });
  it("gives them one value after the other, each with the document the last one made", async () => {
    const { box, user, scripts, changed, ran, turnOn } = await setup();
    await turnOn();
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

  it("uses the document's new id when an undo replaced it on the way", async () => {
    const { box, user, scripts, changed, main, ran, turnOn } = await setup();
    await turnOn();
    // The main process has made another document; the page hears of it a moment later.
    scripts.runFieldEvent.mockImplementationOnce(() => {
      setTimeout(changed, 20);
      return Promise.reject({ code: "unknownDocument", message: "" });
    });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(box("Total")).toHaveValue("15.00"));
    expect(ran()).toHaveLength(2);
    expect(main.doc).toBe(11);
  });

  it.each([
    ["ran too long", { kind: "stopped", reason: "timeout" }, t.notices.timedOut, false],
    ["ended the worker", { kind: "stopped", reason: "workerFailed" }, t.notices.crashed, false],
    ["were off already", { kind: "notEnabled" }, t.notices.lost, true],
  ] satisfies [string, FormScriptOutcome, string, boolean][])(
    "keeps the value without them when they %s, and says so",
    async (_why, outcome, notice, again) => {
      const { box, user, scripts, sent, turnOn } = await setup();
      await turnOn();
      scripts.runFieldEvent.mockResolvedValue(outcome);
      await user.type(box("A"), "15{Tab}");
      expect(await screen.findByText(notice)).toBeInTheDocument();
      await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
      await user.type(box("B"), "25{Tab}");
      await waitFor(() => expect(sent()).toHaveLength(2));
      expect(scripts.runFieldEvent).toHaveBeenCalledTimes(1);
      await press(user, t.dismiss);
      expect(screen.queryByText(notice)).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: t.entryTurnOn }) !== null).toBe(again);
      expect(screen.queryByText(t.entry.stopped) !== null).toBe(!again);
    },
  );

  it.each(["before", "after"])(
    "keeps the reason and the value for a file that needs its password again, asked for %s the answer",
    async (when) => {
      const { box, user, scripts, main, push, opened, layOut, sent, turnOn } = await setup();
      await turnOn();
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
      scripts.get.mockResolvedValue({ state: "stopped", fields: [A, B, TOTAL], calculates: true });
      push({ kind: "opening", tab: 1, displayName: "form.pdf" });
      opened();
      await layOut();
      await waitFor(() => expect(box("A")).toHaveValue("15"));
      expect(sent().at(-1)).toEqual([A, "15"]);
      expect(screen.getByText(t.notices.timedOut)).toBeInTheDocument();
      expect(screen.queryByRole("button", { name: t.entryTurnOn })).not.toBeInTheDocument();
      expect(scripts.enable).toHaveBeenCalledTimes(1);
    },
  );

  it("says that a damaged file cannot use them; filling in goes on, and they are not offered again", async () => {
    const { box, bar, user, scripts, sent, ran } = await setup();
    scripts.enable.mockRejectedValue({ code: "corrupted", message: "" });
    await user.type(box("A"), "15");
    await press(user, "啟用");
    expect(await screen.findByText(t.notices.damaged)).toBeInTheDocument();
    expect(box("A")).toHaveFocus();
    await user.keyboard("0");
    expect(box("A")).toHaveValue("150");
    await press(user, t.dismiss);
    expect(box("A")).toHaveFocus();
    await user.type(box("B"), "25{Tab}");
    await waitFor(() =>
      expect(sent()).toEqual([
        [A, "15"],
        [A, "150"],
        [B, "25"],
      ]),
    );
    expect(bar()).not.toBeInTheDocument();
    expect(screen.getByText(t.entry.stopped)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t.entryTurnOn })).not.toBeInTheDocument();
    expect(ran()).toEqual([]);
    expect(scripts.enable).toHaveBeenCalledTimes(1);
  });

  it("keeps the value when the file turns out to be damaged at a later value", async () => {
    const { box, user, scripts, sent, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockRejectedValue({ code: "corrupted", message: "" });
    await user.type(box("A"), "15{Tab}");
    expect(await screen.findByText(t.notices.damaged)).toBeInTheDocument();
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    expect(box("A")).toHaveValue("15");
  });

  it.each([
    ["is damaged", "before"],
    ["is damaged", "after"],
    ["ran too long", "before"],
  ])("keeps what was typed while they were turned on, when the file %s and needs its password (%s)", async (why, when) => {
    const { box, user, scripts, main, push, opened, layOut, values } = await setup();
    let answer!: () => void;
    scripts.enable.mockImplementationOnce(
      () =>
        new Promise((resolve, reject) => {
          answer = () =>
            why === "is damaged" ? reject({ code: "corrupted", message: "" }) : resolve({ kind: "stopped", reason: "timeout" });
        }),
    );
    await press(user, t.entryTurnOn);
    // One value is sent, and waits; the other is still being typed.
    await user.type(box("A"), "15{Tab}");
    await user.type(box("B"), "2");
    const lose = () => {
      main.doc = 30;
      push({ kind: "passwordNeeded", tab: 1, displayName: "form.pdf", wrong: false, canRemember: false, rememberedFailed: false });
    };
    if (when === "before") lose();
    answer();
    if (when === "after") {
      await pause(20);
      lose();
    }
    await waitFor(() => expect(screen.queryByLabelText("A")).not.toBeInTheDocument());
    if (why !== "is damaged") scripts.get.mockResolvedValue({ state: "stopped", fields: [A, B, TOTAL], calculates: true });
    push({ kind: "opening", tab: 1, displayName: "form.pdf" });
    opened();
    await layOut();
    await waitFor(() => expect([values.get(A), values.get(B)]).toEqual(["15", "2"]));
    expect(screen.getByText(why === "is damaged" ? t.notices.damaged : t.notices.timedOut)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t.entryTurnOn })).not.toBeInTheDocument();
    expect(scripts.enable).toHaveBeenCalledTimes(1);
  });

  it("a reloaded page takes scripts that are still on for off, and can turn them on again", async () => {
    const { box, bar, user, scripts, sent, ran } = await setup({ state: "on" });
    expect(bar()).not.toBeInTheDocument();
    expect(screen.getByText(t.entry.off)).toBeInTheDocument();
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    expect(ran()).toEqual([]);
    await press(user, "啟用");
    await waitFor(() => expect(box("Total")).toHaveValue("15"));
    expect(scripts.enable).toHaveBeenCalledTimes(1);
  });

  it("a reloaded page says that scripts were stopped, and does not offer them", async () => {
    const { box, bar, user, scripts, sent } = await setup({ state: "stopped" });
    expect(bar()).toHaveTextContent(t.notices.stopped);
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    expect(screen.queryByText(t.offer.calculates)).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: t.entryTurnOn })).not.toBeInTheDocument();
    expect(scripts.enable).not.toHaveBeenCalled();
  });

  it("keeps the value when the file was opened again under another id", async () => {
    const { box, user, scripts, main, opened, values, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockImplementation(() => {
      main.doc = 30;
      setTimeout(opened, 50);
      return Promise.resolve({ kind: "stopped", reason: "timeout" });
    });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(values.get(A)).toBe("15"));
    expect(screen.getByText(t.notices.timedOut)).toBeInTheDocument();
  });

  it("goes back to the old value, and says so, when a script refuses the new one", async () => {
    const { box, user, scripts, sent, turnOn } = await setup();
    await turnOn();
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
    const { box, user, scripts, turnOn } = await setup();
    await turnOn();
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

  it("shows what the format script made of a value once the document has it, and its own after an undo", async () => {
    const { box, user, scripts, changed, values, shown, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockImplementation(({ field, event }) => {
      values.set(field, event.value);
      shown.set(field, `${event.value}.00`);
      changed();
      return Promise.resolve({
        kind: "done",
        accepted: true,
        keystroke: null,
        changedFields: [{ page: 0, field, value: event.value, shown: `${event.value}.00` }],
        blockedActions: [],
      });
    });
    await user.type(box("A"), "15{Tab}");
    await waitFor(() => expect(box("A")).toHaveValue("15.00"));
    await pause();
    act(() => {
      values.set(A, "");
      shown.delete(A);
      changed();
    });
    await waitFor(() => expect(box("A")).toHaveValue(""));
  });

  it("goes on showing a value that is sent again because an undo replaced the document", async () => {
    const { box, user, scripts, formsApi, changed, values, turnOn } = await setup();
    await turnOn();
    let answer!: () => void;
    scripts.runFieldEvent
      .mockImplementationOnce(() => Promise.reject({ code: "unknownDocument", message: "" }))
      .mockImplementationOnce(({ field, event }) => {
        return new Promise((resolve) => {
          answer = () => {
            values.set(field, event.value);
            changed();
            resolve({
              kind: "done",
              accepted: true,
              keystroke: null,
              changedFields: [{ page: 0, field, value: event.value, shown: null }],
              blockedActions: [],
            });
          };
        });
      });
    // The list of the document after the undo comes when the value is on its way again.
    let list!: () => void;
    const held = new Promise<void>((resolve) => (list = resolve));
    const fields = formsApi.getPageFields.getMockImplementation()!;
    await user.type(box("Name"), "!{Tab}");
    formsApi.getPageFields.mockImplementation((doc, page) => held.then(() => fields(doc, page)));
    changed();
    await waitFor(() => expect(scripts.runFieldEvent).toHaveBeenCalledTimes(2));
    list();
    await pause();
    expect(box("Name")).toHaveValue("Jane!");
    act(() => answer());
    await pause();
    expect(box("Name")).toHaveValue("Jane!");
  });

  it("fills in the value alone when scripts want to change too many fields, and goes on using them", async () => {
    const { box, user, scripts, sent, ran, turnOn } = await setup();
    await turnOn();
    scripts.runFieldEvent.mockResolvedValueOnce({ kind: "tooManyChanges", blockedActions: [] });
    await user.type(box("A"), "15{Tab}");
    expect(await screen.findByText(t.tooManyChanges)).toBeInTheDocument();
    await waitFor(() => expect(sent()).toEqual([[A, "15"]]));
    await user.type(box("B"), "25{Tab}");
    await waitFor(() => expect(ran()).toHaveLength(2));
  });
});
