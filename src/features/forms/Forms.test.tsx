import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { PointerEventsCheckLevel } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { ExportApi } from "@/features/export/api";
import type { FormsApi } from "@/features/forms/source";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { demoDocument } from "@/features/shell/demo";
import type { DocumentPermissions, Rotation, ShellDocument } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { SavingApi } from "@/features/saving/api";
import type { EditingApi } from "@/features/thumbnails/api";
import { rectToBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type { FormDataImportOutcome, FormField } from "@/ipc/generated/contract";

const t = strings.forms;

const place = (y: number) => ({ x0: 72, y0: y, x1: 300, y1: y + 24 });
const field = (id: number, label: string, extra: Partial<FormField> = {}): FormField => ({
  id,
  group: id,
  kind: "text",
  rect: place(100 + id * 30),
  label,
  value: "",
  onValue: null,
  options: [],
  readOnly: false,
  required: false,
  multiline: false,
  password: false,
  editable: false,
  multiSelect: false,
  maxLen: null,
  hasScript: false,
  ...extra,
});

/** The page's fields, in the order the worker lists them (the page's own order). */
const FIELDS: FormField[] = [
  field(6, "Your name", { value: "Jane" }),
  field(7, "Notes", { multiline: true }),
  field(8, "Code", { maxLen: 5 }),
  field(11, "I agree", { kind: "checkbox", value: "Off", onValue: "Yes" }),
  field(14, "Size", { kind: "radio", group: 21, value: "Off", onValue: "Small" }),
  field(17, "Size", { kind: "radio", group: 21, value: "Off", onValue: "Medium" }),
  field(
    22,
    "Country",
    {
      kind: "combo",
      value: "TW",
      options: [
        { value: "TW", label: "Taiwan" },
        { value: "JP", label: "Japan" },
      ],
    },
  ),
  field(23, "Fruit", {
    kind: "list",
    value: "banana",
    options: [
      { value: "apple", label: "apple" },
      { value: "banana", label: "banana" },
    ],
  }),
  field(24, "Locked", { value: "fixed", readOnly: true }),
  field(25, "Required", { required: true }),
  field(26, "Amount", { hasScript: true }),
  field(27, "Secret", { password: true }),
];

type Options = {
  permissions?: DocumentPermissions;
  document?: Partial<ShellDocument>;
  /** The main process moves on with every edit, as it does: a new document id, with changes. */
  live?: boolean;
  /** The new document is announced this long after the edit is answered (a big document is). */
  announceAfterMs?: number;
};

async function setup({
  permissions = ALL_PERMISSIONS,
  document = {},
  live = false,
  announceAfterMs = 0,
}: Options = {}) {
  /** The document as the main process has it, which the page shows a moment later. */
  const main = { doc: 5, unsaved: false };
  const editing = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(() => {
      if (live) {
        const move = () => {
          main.doc += 1;
          main.unsaved = true;
        };
        if (announceAfterMs > 0) setTimeout(move, announceAfterMs);
        else move();
      }
      return Promise.resolve();
    }),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  } satisfies EditingApi;
  const saving = {
    save: vi.fn<SavingApi["save"]>(() => Promise.resolve({ incremental: false, redaction: null })),
    saveAs: vi.fn<SavingApi["saveAs"]>(() => Promise.resolve(null)),
    closeWindow: vi.fn<SavingApi["closeWindow"]>(() => Promise.resolve()),
    privacyExport: vi.fn<SavingApi["privacyExport"]>(() => Promise.resolve(true)),
    encryptCopy: vi.fn<SavingApi["encryptCopy"]>(() => Promise.resolve(true)),
    decryptCopy: vi.fn<SavingApi["decryptCopy"]>(() => Promise.resolve(true)),
    pageMarksCopy: vi.fn<SavingApi["pageMarksCopy"]>(() => Promise.resolve(true)),
    compressImages: vi.fn<SavingApi["compressImages"]>(() => Promise.resolve(null)),
  } satisfies SavingApi;
  const formsApi = {
    getPageFields: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? FIELDS : [])),
  } satisfies FormsApi;
  const exportApi = {
    exportPages: vi.fn<ExportApi["exportPages"]>(),
    cancel: vi.fn<ExportApi["cancel"]>(() => Promise.resolve()),
    exportFormData: vi.fn<NonNullable<ExportApi["exportFormData"]>>(() =>
      Promise.resolve({ kind: "written", count: 10, truncated: false, severalChoices: 0 }),
    ),
    pickFormDataImport: vi.fn<NonNullable<ExportApi["pickFormDataImport"]>>(() =>
      Promise.resolve({ kind: "cancelled" }),
    ),
  } satisfies ExportApi;
  const shell = (doc: number, extra: Partial<ShellDocument> = {}) => (
    <ReaderShell
      state={{ kind: "open", document: { ...demoDocument, doc, permissions, hasForm: true, ...document, ...extra } }}
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      savingApi={saving}
      exportApi={exportApi}
      formsApi={formsApi}
      latest={live ? () => ({ ...main }) : undefined}
    />
  );
  const view = render(shell(5));
  const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
  const canvas = screen.getByRole("main");
  Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
  Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
  act(() => canvas.dispatchEvent(new Event("scroll")));
  await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(5, 0));
  await screen.findByRole("textbox", { name: "Your name" });
  return {
    editing,
    saving,
    exportApi,
    formsApi,
    main,
    user,
    show: (doc: number, extra?: Partial<ShellDocument>) => view.rerender(shell(doc, extra)),
    box: (label: string) => screen.getByLabelText(label),
  };
}

describe("filling in a form (B2-09)", () => {
  it("shows the fields where the page lists them, in its order, with what they are", async () => {
    const { box } = await setup();
    const order = Array.from(document.querySelectorAll("[data-page-fields] [data-field]")).map((element) =>
      element.getAttribute("aria-label"),
    );
    expect(order).toEqual(
      FIELDS.map((each) => (each.kind === "radio" ? t.choice(each.label!, each.onValue!) : each.label)),
    );
    expect(box("Your name")).toHaveValue("Jane");
    expect(box("Notes").tagName).toBe("TEXTAREA");
    expect(box("Code")).toHaveAttribute("maxlength", "5");
    expect(box("Secret")).toHaveAttribute("type", "password");
    expect(box("Locked")).toHaveAttribute("readonly");
    expect(box("Required")).toHaveAttribute("aria-required", "true");
    expect(box("Required")).toHaveAttribute("aria-invalid", "true");
    expect(box("I agree")).not.toBeChecked();
    expect(box("Country")).toHaveValue("TW");
    expect(within(box("Country")).getByRole("option", { name: "Taiwan" })).toBeInTheDocument();
    expect(box("Fruit")).toHaveValue("banana");
    // The buttons of a group are one group for the keyboard.
    expect(box(t.choice("Size", "Small"))).toHaveAttribute("name", "field-21");
    expect(box(t.choice("Size", "Medium"))).toHaveAttribute("name", "field-21");
  });

  it("puts each field where its rectangle is on the page, and turns with the page", async () => {
    const { box, user } = await setup();
    const layer = () => document.querySelector<HTMLElement>("[data-page-fields]")!;
    const placed = (element: HTMLElement) => ({
      left: parseFloat(element.style.left),
      top: parseFloat(element.style.top),
      width: parseFloat(element.style.width),
      height: parseFloat(element.style.height),
    });
    const expected = (rotation: Rotation) =>
      rectToBox(FIELDS[0]!.rect, demoDocument.pages[0]!, rotation, {
        width: parseFloat(layer().style.width),
        height: parseFloat(layer().style.height),
      });
    const expectPlaced = (rotation: Rotation) => {
      const actual = placed(box("Your name"));
      const want = expected(rotation);
      for (const side of ["left", "top", "width", "height"] as const) expect(actual[side]).toBeCloseTo(want[side], 2);
    };
    expectPlaced(0);
    const before = placed(box("Your name"));
    // Turned a quarter: the page's box and the field in it are both turned.
    await user.keyboard("{Control>}]{/Control}");
    await waitFor(() => expect(placed(box("Your name"))).not.toEqual(before));
    expectPlaced(90);
  });

  it("sends a text field when the user leaves it, once, and keeps what was typed", async () => {
    const { editing, user, box } = await setup();
    const name = box("Your name");
    await user.clear(name);
    await user.type(name, "林 小明");
    expect(editing.applyEdit).not.toHaveBeenCalled();
    await user.tab();
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(editing.applyEdit).toHaveBeenCalledWith(5, {
      kind: "setFieldValue",
      page: 0,
      field: 6,
      value: "林 小明",
    });
    // Until the document has it, the box shows what the user made of it.
    expect(name).toHaveValue("林 小明");
    // Nothing changed: nothing is sent.
    await user.click(box("Notes"));
    await user.tab();
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
  });

  it("sends a one-line field on Enter, and gives up a draft on Escape", async () => {
    const { editing, user, box } = await setup();
    const name = box("Your name");
    await user.type(name, " Q.{Enter}");
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, expect.objectContaining({ field: 6, value: "Jane Q." }));
    await user.click(box("Code"));
    await user.type(box("Code"), "AB{Escape}");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(box("Code")).toHaveValue("");
    // In several lines Enter is a line break; Ctrl+Enter is done.
    const notes = box("Notes");
    await user.click(notes);
    await user.type(notes, "one{Enter}two");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    await user.keyboard("{Control>}{Enter}{/Control}");
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, expect.objectContaining({ field: 7, value: "one\ntwo" }));
  });

  it("sends a check box and a radio button at once, each way", async () => {
    const { editing, user, box } = await setup();
    await user.click(box("I agree"));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, { kind: "setFieldValue", page: 0, field: 11, value: "Yes" });
    expect(box("I agree")).toBeChecked();
    await user.click(box("I agree"));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, { kind: "setFieldValue", page: 0, field: 11, value: "Off" });
    await user.click(box(t.choice("Size", "Medium")));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, { kind: "setFieldValue", page: 0, field: 17, value: "Medium" });
  });

  it("sends a drop-down list and a list box when the user picks", async () => {
    const { editing, user, box } = await setup();
    await user.selectOptions(box("Country"), "JP");
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, { kind: "setFieldValue", page: 0, field: 22, value: "JP" });
    await user.selectOptions(box("Fruit"), "apple");
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, { kind: "setFieldValue", page: 0, field: 23, value: "apple" });
  });

  it("takes back what could not be made, and says so", async () => {
    const { editing, user, box } = await setup();
    editing.applyEdit.mockRejectedValueOnce({ code: "invalidArgument", message: "" });
    await user.type(box("Your name"), "x");
    await user.tab();
    expect(await screen.findByText(t.failed)).toBeInTheDocument();
    await waitFor(() => expect(box("Your name")).toHaveValue("Jane"));
    editing.applyEdit.mockRejectedValueOnce({ code: "limitExceeded", message: "" });
    await user.click(box("I agree"));
    expect(await screen.findByText(strings.pages.saveFirst)).toBeInTheDocument();
    await waitFor(() => expect(box("I agree")).not.toBeChecked());
  });

  it("keeps the focus where it is when the document answers with its new fields", async () => {
    const { user, show, box, formsApi } = await setup();
    await user.type(box("Your name"), "!");
    await user.tab();
    // The next field in the page's order has the focus.
    const notes = box("Notes");
    expect(notes).toHaveFocus();
    // The document is a new one now, with the value in it; the boxes are the same ones.
    formsApi.getPageFields.mockImplementation((_doc, page) =>
      Promise.resolve(page === 0 ? FIELDS.map((each) => (each.id === 6 ? { ...each, value: "Jane!" } : each)) : []),
    );
    show(6);
    await waitFor(() => expect(box("Your name")).toHaveValue("Jane!"));
    expect(box("Notes")).toBe(notes);
    expect(notes).toHaveFocus();
  });

  it("says that the scripts of a field are not run, when the user enters it", async () => {
    const { box, user } = await setup();
    await user.click(box("Amount"));
    expect(await screen.findByText(t.scriptNotRun)).toBeInTheDocument();
  });

  it("can only be looked at when the author forbids filling in the form (MVP-19)", async () => {
    const { editing, box, user } = await setup({ permissions: { ...ALL_PERMISSIONS, fillForms: false } });
    // A text box can still be read and selected; the rest cannot be used.
    expect(box("Your name")).toHaveAttribute("readonly");
    expect(box("Your name")).toHaveValue("Jane");
    for (const label of ["I agree", "Country"]) expect(box(label)).toBeDisabled();
    for (const label of ["Your name", "I agree", "Country"]) {
      expect(box(label)).toHaveAttribute("title", t.notAllowed);
    }
    await user.click(box("I agree"));
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("leaves the keys of a list of options to the list", async () => {
    const { box, user } = await setup();
    await user.click(box("Fruit"));
    await user.keyboard("{Home}");
    // Home chose the first option; the page did not go to its first page.
    expect(screen.getByRole("contentinfo")).toHaveTextContent(strings.statusBar.pageStatus(1, 12, strings.toolbar.fitWidth));
  });

  it("keeps a password field's value local, explains it is not saved, and never calls setFieldValue (#864)", async () => {
    const { editing, saving, user, box, show } = await setup({ live: true, document: { session: 1 } });
    const secret = box("Secret");
    expect(secret).toHaveAttribute("type", "password");
    expect(secret).toHaveAttribute("title", t.passwordNotSaved);

    await user.click(secret);
    expect(await screen.findByText(t.passwordNotSaved)).toBeInTheDocument();

    await user.type(secret, "Pass123");
    expect(secret).toHaveValue("Pass123");
    await user.keyboard("{Enter}");
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(secret).toHaveValue("Pass123");

    // Saving while only a password field was typed does not send setFieldValue or mark the document dirty.
    await user.click(secret);
    await user.keyboard("{Control>}s{/Control}");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(saving.save).not.toHaveBeenCalled();

    // Editing another field updates `doc` in the same session while keeping the tab-local password value intact.
    await user.type(box("Your name"), "!{Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect(editing.applyEdit).toHaveBeenCalledWith(5, {
      kind: "setFieldValue",
      page: 0,
      field: 6,
      value: "Jane!",
    });
    show(6);
    expect(box("Secret")).toHaveValue("Pass123");

    // Escape discards what was typed during the current focus session without calling setFieldValue.
    await user.click(box("Secret"));
    await user.type(box("Secret"), "extra{Escape}");
    expect(box("Secret")).toHaveValue("Pass123");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);

    // Opening a different document clears the previous document's tab-local password values.
    show(7, { session: 2 });
    expect(box("Secret")).toHaveValue("");
  });
});

describe("flattening the form (B2-09)", () => {
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    return screen.findByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) });
  };

  it("is offered for a document with a form, asked about, and followed by where to save it", async () => {
    const { editing, saving, user } = await setup({ live: true });
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.flattenDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.flattenDialog.confirm }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledWith(5, { kind: "flattenForm" }));
    // Where to save is asked at once, for the document that edit made (the flattened one).
    await waitFor(() => expect(saving.saveAs).toHaveBeenCalledWith(6));
    expect(saving.saveAs).toHaveBeenCalledTimes(1);
  });

  it("can be given up", async () => {
    const { editing, user } = await setup();
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.flattenDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.flattenDialog.cancel }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t.flattenDialog.title })).toBeNull());
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("says so when it cannot be done, and asks for no file", async () => {
    const { editing, saving, user } = await setup();
    editing.applyEdit.mockRejectedValueOnce({ code: "invalidArgument", message: "" });
    await user.click(await openMenu(user));
    await user.click(within(await screen.findByRole("dialog", { name: t.flattenDialog.title })).getByRole("button", { name: t.flattenDialog.confirm }));
    expect(await screen.findByText(t.flattenFailed)).toBeInTheDocument();
    expect(saving.saveAs).not.toHaveBeenCalled();
  });

  it("is not offered without a form, and says why when the author forbids it", async () => {
    const without = await setup({ document: { hasForm: false } });
    await without.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    expect(screen.queryByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) })).toBeNull();
  });

  it("says that the author does not allow it, and does nothing (MVP-19)", async () => {
    const { editing, user } = await setup({ permissions: { ...ALL_PERMISSIONS, fillForms: false } });
    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.click(item);
    expect(screen.queryByRole("dialog", { name: t.flattenDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });
});

describe("sending values one after another (B2-09)", () => {
  const nameEdit = { kind: "setFieldValue", page: 0, field: 6, value: "Jane!" };
  const notesEdit = { kind: "setFieldValue", page: 0, field: 7, value: "x" };

  it("sends each value with the document the one before made, without waiting for the page to show it", async () => {
    const { editing, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    await user.tab();
    await user.type(box("Notes"), "x");
    await user.tab();
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect(editing.applyEdit).toHaveBeenNthCalledWith(1, 5, nameEdit);
    expect(editing.applyEdit).toHaveBeenNthCalledWith(2, 6, notesEdit);
  });

  it("sends the next value only once the one before was answered", async () => {
    const { editing, main, user, box } = await setup({ live: true });
    let answer = () => {};
    editing.applyEdit.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          answer = () => {
            main.doc += 1;
            main.unsaved = true;
            resolve();
          };
        }),
    );
    await user.type(box("Your name"), "!");
    await user.tab();
    await user.type(box("Notes"), "x");
    await user.tab();
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    answer();
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(6, notesEdit);
  });

  function holdNextEdit(editing: Awaited<ReturnType<typeof setup>>["editing"], hold: "request" | "reply" = "request") {
    let finish!: () => void;
    let fail!: (reason: unknown) => void;
    const held = new Promise<void>((resolve, reject) => {
      finish = resolve;
      fail = reject;
    });
    const apply = editing.applyEdit.getMockImplementation()!;
    editing.applyEdit.mockImplementationOnce(async (...args) => {
      // The new document can be announced before the command that made it answers.
      if (hold === "reply") {
        await apply(...args);
        return held;
      }
      await held;
      return apply(...args);
    });
    return { finish, fail };
  }

  const selected = (...ids: number[]) =>
    FIELDS.map((each) => ids.includes(each.id) ? { ...each, value: each.onValue! } : each);

  it.each([
    { control: "radio", fields: [14, 17, 14], values: ["Small", "Medium", "Small"] },
    { control: "checkbox", fields: [11, 11, 11], values: ["Yes", "Off", "Yes"] },
    { control: "drop-down", fields: [22, 22, 22], values: ["JP", "TW", "JP"] },
  ])("saves the last of three rapid $control choices (#960)", async ({ control, fields, values }) => {
    const { editing, saving, user, box } = await setup({ live: true });
    const first = holdNextEdit(editing);
    for (const value of values) {
      if (control === "radio") await user.click(box(t.choice("Size", value)));
      else if (control === "checkbox") await user.click(box("I agree"));
      else await user.selectOptions(box("Country"), value);
    }
    await user.keyboard("{Control>}s{/Control}");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(saving.save).not.toHaveBeenCalled();
    await act(async () => first.finish());
    expect(editing.applyEdit.mock.calls).toEqual(
      values.map((value, i) => [5 + i, { kind: "setFieldValue", page: 0, field: fields[i], value }]),
    );
    expect(saving.save).toHaveBeenCalledWith(8);
  });

  it("ignores an older page reply between clicks and follows undo after the last choice (#960)", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const small = box(t.choice("Size", "Small"));
    const medium = box(t.choice("Size", "Medium"));
    let answer!: (fields: FormField[]) => void;
    const first = new Promise<FormField[]>((resolve) => { answer = resolve; });
    formsApi.getPageFields.mockImplementation((doc, page) => {
      if (page !== 0) return Promise.resolve([]);
      return doc === 6 ? first : Promise.resolve(selected(doc === 8 ? 14 : 17));
    });

    await user.click(small);
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await user.click(medium);
    await act(async () => answer(selected(14)));
    expect(medium).toBeChecked();
    expect(medium).toHaveFocus();
    await user.click(small);
    expect(editing.applyEdit).toHaveBeenLastCalledWith(7, expect.objectContaining({ field: 14, value: "Small" }));
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(8, 0));
    expect(small).toBeChecked();
    main.doc = 9; // Undo restores Medium.
    show(main.doc);
    await waitFor(() => expect(medium).toBeChecked());
    expect(small).not.toBeChecked();
  });

  it("keeps a queued choice when the page catches up with earlier edits (#960)", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const small = box(t.choice("Size", "Small"));
    const medium = box(t.choice("Size", "Medium"));
    const versions = new Map([[6, selected(11)], [7, selected(11, 14)], [8, selected(11, 17)]]);
    formsApi.getPageFields.mockImplementation(async (doc, page) => page === 0 ? versions.get(doc)! : []);
    const first = holdNextEdit(editing);
    await user.click(box("I agree"));
    await user.click(small);
    await user.click(medium);
    await act(async () => first.finish());
    expect(main.doc).toBe(8);

    // Even the document that the last edit started on can reach the view late.
    for (const doc of [6, 7, 8]) {
      await act(async () => show(doc));
      await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(doc, 0));
      expect(medium).toBeChecked();
      expect(small).not.toBeChecked();
    }
  });

  it("keeps an undo that arrives before the radio edit answers and lets the user pick again (#960)", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const small = box(t.choice("Size", "Small"));
    const medium = box(t.choice("Size", "Medium"));
    formsApi.getPageFields.mockImplementation(async (doc, page) => page === 0 ? selected(doc === 7 ? 14 : 17) : []);
    main.doc = 6;
    show(main.doc);
    await waitFor(() => expect(medium).toBeChecked());

    const edit = holdNextEdit(editing, "reply");
    await user.click(small);
    show(main.doc, { canUndo: true });
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(7, 0));
    await user.keyboard("{Control>}z{/Control}");
    expect(editing.undo).toHaveBeenCalledWith(7, undefined);
    main.doc = 8;
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(8, 0));
    await waitFor(() => expect(medium).toBeChecked());
    await act(async () => edit.finish());
    expect(medium).toBeChecked();
    expect(small).not.toBeChecked();
    await user.click(small);
    expect(editing.applyEdit).toHaveBeenLastCalledWith(8, { kind: "setFieldValue", page: 0, field: 14, value: "Small" });
  });

  it.each(["pending", "answered"])("shows the same radio option on another page with the edit %s (#960)", async (state) => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const label = t.choice("Size", "Small");
    const first = box(label);
    formsApi.getPageFields.mockImplementation(async (doc, page) => {
      if (page === 0) return selected(14);
      if (page !== demoDocument.pages.length - 1) return [];
      return [field(19, "Size", { kind: "radio", group: 21, onValue: "Small", value: doc === 6 ? "Small" : "Off" })];
    });
    const edit = holdNextEdit(editing, state === "pending" ? "request" : "reply");
    await user.click(first);
    if (state === "answered") {
      show(main.doc);
      await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
      await act(async () => edit.finish());
    }
    await user.keyboard("{End}");
    await waitFor(() => expect(first).not.toBeInTheDocument());
    const repeated = await screen.findByLabelText(label);
    expect(repeated).toBeChecked();
    if (state === "pending") await act(async () => edit.finish());
  });

  it("shows repeated options together and keeps one keyboard group (#960)", async () => {
    const { editing, main, user, formsApi, show } = await setup({ live: true });
    const label = t.choice("Size", "Small");
    formsApi.getPageFields.mockImplementation(async (_doc, page) => {
      if (page === 0) return FIELDS;
      if (page !== 1) return [];
      return [field(19, "Size", { kind: "radio", group: 21, onValue: "Small", value: "Off" })];
    });
    main.doc = 6;
    show(main.doc);
    await waitFor(() => expect(screen.getAllByLabelText(label)).toHaveLength(2));
    const [first, repeated] = screen.getAllByLabelText(label);
    const medium = screen.getByLabelText(t.choice("Size", "Medium"));
    const edit = holdNextEdit(editing);
    await user.click(repeated!);
    expect(editing.applyEdit).toHaveBeenCalledWith(6, { kind: "setFieldValue", page: 1, field: 19, value: "Small" });
    expect(first).toBeChecked();
    expect(repeated).toBeChecked();
    expect(repeated).toHaveFocus();
    await user.keyboard("{ArrowRight}");
    expect(medium).toHaveFocus();
    expect(medium).toBeChecked();
    expect(first).not.toBeChecked();
    expect(repeated).not.toBeChecked();
    await act(async () => edit.finish());
    expect(editing.applyEdit).toHaveBeenLastCalledWith(7, expect.objectContaining({ field: 17, value: "Medium" }));
  });

  it("ignores failure of an earlier click on the same radio button (#960)", async () => {
    const { editing, user, box } = await setup({ live: true });
    const small = box(t.choice("Size", "Small"));
    const medium = box(t.choice("Size", "Medium"));
    const first = holdNextEdit(editing);
    await user.click(small);
    await user.click(medium);
    await user.click(small);
    await act(async () => first.fail({ code: "invalidArgument" }));
    expect(small).toBeChecked();
    expect(medium).not.toBeChecked();
  });

  /** The fields as the document has them once `id` has `value`. */
  const having = (id: number, value: string) => FIELDS.map((each) => (each.id === id ? { ...each, value } : each));

  /** Holds back the fields of document 6, the one the first edit makes. */
  function holdFirstReply(formsApi: Awaited<ReturnType<typeof setup>>["formsApi"]) {
    let answer!: (fields: FormField[]) => void;
    const first = new Promise<FormField[]>((resolve) => { answer = resolve; });
    formsApi.getPageFields.mockImplementation((doc, page) => {
      if (page !== 0) return Promise.resolve([]);
      return doc === 6 ? first : Promise.resolve(FIELDS);
    });
    return answer;
  }

  it("keeps a check box as the user left it when an older page reply arrives", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const agree = box("I agree");
    const answer = holdFirstReply(formsApi);
    await user.click(agree);
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await user.click(agree);
    await act(async () => answer(having(11, "Yes")));
    expect(agree).not.toBeChecked();
    await user.click(agree);
    expect(editing.applyEdit).toHaveBeenLastCalledWith(7, { kind: "setFieldValue", page: 0, field: 11, value: "Yes" });
  });

  it("keeps a drop-down as the user left it when an older page reply arrives", async () => {
    const { main, user, box, formsApi, show } = await setup({ live: true });
    const answer = holdFirstReply(formsApi);
    await user.selectOptions(box("Country"), "JP");
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await user.selectOptions(box("Country"), "TW");
    await act(async () => answer(having(22, "JP")));
    expect(box("Country")).toHaveValue("TW");
  });

  it("keeps what is being typed when the value sent before it arrives", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const answer = holdFirstReply(formsApi);
    await user.type(box("Notes"), "one");
    await user.tab();
    show(main.doc);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await user.type(box("Notes"), " two");
    await act(async () => answer(having(7, "one")));
    expect(box("Notes")).toHaveValue("one two");
    await user.tab();
    expect(editing.applyEdit).toHaveBeenLastCalledWith(6, { kind: "setFieldValue", page: 0, field: 7, value: "one two" });
  });

  it("sends a value typed back to what the page still lists", async () => {
    const { editing, user, box } = await setup({ live: true });
    await user.type(box("Notes"), "one");
    await user.tab();
    await user.clear(box("Notes"));
    await user.tab();
    expect(editing.applyEdit).toHaveBeenLastCalledWith(6, { kind: "setFieldValue", page: 0, field: 7, value: "" });
  });

  /** A field of each kind, and a value to give it. */
  const KINDS = [
    { label: "I agree", id: 11, value: "Yes" },
    { label: "Country", id: 22, value: "JP" },
    { label: "Fruit", id: 23, value: "apple" },
    { label: "Notes", id: 7, value: "typed" },
  ];
  const valueOf = (control: HTMLInputElement) =>
    control.type === "checkbox" ? (control.checked ? "Yes" : "Off") : control.value;
  async function give(user: Awaited<ReturnType<typeof setup>>["user"], control: HTMLElement, value: string) {
    if (control instanceof HTMLSelectElement) await user.selectOptions(control, value);
    else if (control instanceof HTMLTextAreaElement) await user.type(control, value);
    else await user.click(control);
    await user.tab();
  }

  it.each(KINDS)("shows what the document has again after an undo: $label", async ({ label, id, value }) => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const control = box(label) as HTMLInputElement;
    const before = valueOf(control);
    formsApi.getPageFields.mockImplementation(async (doc, page) => {
      if (page !== 0) return [];
      return doc === 6 ? having(id, value) : FIELDS;
    });
    await give(user, control, value);
    await act(async () => show(main.doc));
    expect(valueOf(control)).toBe(value);
    main.doc = 7; // Undo.
    await act(async () => show(main.doc));
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(7, 0));
    await waitFor(() => expect(valueOf(control)).toBe(before));
    // Only passing through the field must not send the undone value again.
    act(() => control.focus());
    await user.tab();
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
  });

  it("treats the check boxes of one field as one choice in rapid clicks", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const pair = [
      field(31, "Agree", { kind: "checkbox", group: 30, value: "Off", onValue: "yes" }),
      field(32, "Disagree", { kind: "checkbox", group: 30, value: "Off", onValue: "no" }),
    ];
    formsApi.getPageFields.mockImplementation(async (_doc, page) => (page === 0 ? pair : []));
    main.doc = 6;
    show(main.doc);
    await waitFor(() => expect(box("Agree")).toBeInTheDocument());
    const first = holdNextEdit(editing);
    await user.click(box("Agree"));
    await user.click(box("Disagree"));
    expect(box("Agree")).not.toBeChecked();
    await user.click(box("Agree"));
    expect(box("Disagree")).not.toBeChecked();
    await act(async () => first.finish());
    expect(editing.applyEdit.mock.calls.map(([, edit]) => edit)).toEqual([
      { kind: "setFieldValue", page: 0, field: 31, value: "yes" },
      { kind: "setFieldValue", page: 0, field: 32, value: "no" },
      { kind: "setFieldValue", page: 0, field: 31, value: "yes" },
    ]);
  });

  /** Shows a page with only these fields. */
  async function showOnly(fields: FormField[]) {
    const view = await setup({ live: true });
    view.formsApi.getPageFields.mockImplementation(async (_doc, page) => (page === 0 ? fields : []));
    view.main.doc = 6;
    view.show(6);
    await waitFor(() => expect(view.box(fields[0]!.label!)).toBeInTheDocument());
    return view;
  }

  it("treats the boxes of one text field as one value in rapid edits", async () => {
    const { editing, user, box } = await showOnly([
      field(41, "Name here", { group: 40 }),
      field(42, "Name there", { group: 40 }),
    ]);
    const fill = async (label: string, value: string) => {
      await user.clear(box(label));
      await user.type(box(label), value);
      await user.tab();
    };
    const first = holdNextEdit(editing);
    await fill("Name here", "x");
    expect(box("Name there")).toHaveValue("x");
    await fill("Name there", "y");
    expect(box("Name here")).toHaveValue("y");
    await fill("Name here", "x");
    await act(async () => first.finish());
    expect(editing.applyEdit.mock.calls.map(([, edit]) => edit)).toEqual([
      { kind: "setFieldValue", page: 0, field: 41, value: "x" },
      { kind: "setFieldValue", page: 0, field: 42, value: "y" },
      { kind: "setFieldValue", page: 0, field: 41, value: "x" },
    ]);
  });

  it("sends what is typed in a drop-down, and shows the document's value after an undo", async () => {
    const options = [{ value: "red", label: "Red" }];
    const colour = (value: string) => [field(43, "Colour", { kind: "combo", editable: true, options, value })];
    const { editing, main, user, box, formsApi, show } = await showOnly(colour("red"));
    await user.clear(box("Colour"));
    await user.type(box("Colour"), "teal{Enter}");
    expect(editing.applyEdit.mock.calls).toEqual([[6, { kind: "setFieldValue", page: 0, field: 43, value: "teal" }]]);
    formsApi.getPageFields.mockImplementation(async (doc, page) => (page === 0 ? colour(doc === 7 ? "teal" : "red") : []));
    await act(async () => show(main.doc));
    expect(box("Colour")).toHaveValue("teal");
    main.doc = 8; // Undo.
    await act(async () => show(main.doc));
    await waitFor(() => expect(box("Colour")).toHaveValue("red"));
  });

  it("sends nothing when what was typed is taken back", async () => {
    const { editing, user, box } = await setup({ live: true });
    await user.type(box("Notes"), "x{Backspace}");
    await user.tab();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("keeps a value that is being applied when the page of the document before it arrives", async () => {
    const { editing, user, box, formsApi, show } = await setup({ live: true });
    await user.click(box("I agree"));
    holdNextEdit(editing);
    await user.selectOptions(box("Country"), "JP");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    await act(async () => show(6));
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    expect(box("Country")).toHaveValue("JP");
  });

  it("keeps the newest value when an older one of the same field starts to be applied", async () => {
    const { editing, user, box } = await setup({ live: true });
    const first = holdNextEdit(editing);
    holdNextEdit(editing);
    await user.click(box("I agree"));
    await user.selectOptions(box("Country"), "JP");
    await user.selectOptions(box("Country"), "TW");
    await act(async () => first.finish());
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect(box("Country")).toHaveValue("TW");
  });

  it.each(KINDS)("skips a page from before the newest value: $label", async ({ label, id, value }) => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    const control = box(label) as HTMLInputElement;
    main.doc = 7; // Edits elsewhere in the document, which the page has yet to catch up with.
    await give(user, control, value);
    expect(editing.applyEdit).toHaveBeenLastCalledWith(7, { kind: "setFieldValue", page: 0, field: id, value });
    await act(async () => show(6));
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    expect(valueOf(control)).toBe(value);
  });

  it("waits for the document an edit made to be announced, which can come after the answer", async () => {
    const { editing, user, box } = await setup({ live: true, announceAfterMs: 100 });
    await user.selectOptions(box("Country"), "JP");
    await user.selectOptions(box("Fruit"), "apple");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect(editing.applyEdit).toHaveBeenNthCalledWith(1, 5, { kind: "setFieldValue", page: 0, field: 22, value: "JP" });
    expect(editing.applyEdit).toHaveBeenNthCalledWith(2, 6, { kind: "setFieldValue", page: 0, field: 23, value: "apple" });
  });

  it("saves the document that was announced late, not the one the page still shows", async () => {
    const { saving, user, box } = await setup({ live: true, announceAfterMs: 100 });
    await user.type(box("Your name"), "!{Enter}");
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(saving.save).toHaveBeenCalledWith(6));
  });

  it("goes on with the next value after one that could not be made", async () => {
    const { editing, user, box } = await setup({ live: true });
    editing.applyEdit.mockRejectedValueOnce({ code: "invalidArgument", message: "" });
    await user.type(box("Your name"), "!");
    await user.tab();
    await user.type(box("Notes"), "x");
    await user.tab();
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    // The first one changed nothing, so the document is still the first one.
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, notesEdit);
  });

  it("sends the value being typed before saving, and saves the document it made (Ctrl+S)", async () => {
    const { editing, saving, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    // Still in the box: nothing was sent yet, and the document has no changes.
    expect(editing.applyEdit).not.toHaveBeenCalled();
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(saving.save).toHaveBeenCalledWith(6));
    expect(editing.applyEdit).toHaveBeenCalledWith(5, nameEdit);
    expect(saving.save).toHaveBeenCalledTimes(1);
  });

  it("sends the value being typed before asking where to save a copy (Ctrl+Shift+S)", async () => {
    const { editing, saving, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    await user.keyboard("{Control>}{Shift>}s{/Shift}{/Control}");
    await waitFor(() => expect(saving.saveAs).toHaveBeenCalledWith(6));
    expect(editing.applyEdit).toHaveBeenCalledWith(5, nameEdit);
  });

  it("saves the document a value in flight made, not the one the page still shows", async () => {
    const { saving, user, box } = await setup({ live: true });
    // Left with Enter: the value is on its way when the key for saving comes.
    await user.type(box("Your name"), "!{Enter}");
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(saving.save).toHaveBeenCalledWith(6));
  });

  it("leaves the user in the box they were typing in, to go on after saving", async () => {
    const { saving, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(saving.save).toHaveBeenCalledWith(6));
    await waitFor(() => expect(box("Your name")).toHaveFocus());
  });

  it("does not save a document without changes", async () => {
    const { editing, saving, user, box } = await setup({ live: true });
    await user.click(box("Your name"));
    await user.keyboard("{Control>}s{/Control}");
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(saving.save).not.toHaveBeenCalled();
  });
});

describe("leaving a field by scrolling its page away (#996)", () => {
  const COLOUR = field(28, "Colour", { kind: "combo", editable: true, options: [{ value: "red", label: "Red" }], value: "red" });

  /** A form whose first page, with every field, can be scrolled out of what is kept mounted. */
  async function setupScrolling() {
    const view = await setup({ live: true });
    /** What the document has now: each value that is sent changes it. */
    let fields = [...FIELDS, COLOUR];
    view.formsApi.getPageFields.mockImplementation(async (_doc, page) => (page === 0 ? fields : []));
    const apply = view.editing.applyEdit.getMockImplementation()!;
    view.editing.applyEdit.mockImplementation(async (doc, edit) => {
      await apply(doc, edit);
      if (edit.kind === "setFieldValue") {
        fields = fields.map((each) => (each.id === edit.field ? { ...each, value: edit.value } : each));
      }
    });
    view.main.doc = 6;
    view.show(6);
    await waitFor(() => expect(view.box("Colour")).toBeInTheDocument());
    const canvas = screen.getByRole("main");
    // Browsers fire `scroll` after scrollTop changes; jsdom does not.
    const scrollTo = (top: number) =>
      act(() => {
        canvas.scrollTop = top;
        canvas.dispatchEvent(new Event("scroll"));
      });
    return {
      ...view,
      scrollTo,
      /** Saves, which waits for every value on its way: the document must be this one by then. */
      expectSaved: async (doc: number) => {
        await view.user.keyboard("{Control>}s{/Control}");
        await waitFor(() => expect(view.saving.save).toHaveBeenCalled());
        expect(view.saving.save.mock.calls).toEqual([[doc]]);
      },
      /** Like the wheel: the focus does not move first, so the field gets no blur event from the user. */
      scrollAway: () => {
        scrollTo(6000);
        expect(screen.queryByLabelText("Your name")).not.toBeInTheDocument();
      },
      scrollBack: async () => {
        scrollTo(0);
        await screen.findByLabelText("Your name");
      },
    };
  }
  const sent = (field: number, value: string) => ({ kind: "setFieldValue", page: 0, field, value });

  it.each([
    { what: "a text field", label: "Your name", id: 6, typed: "Jane Doe" },
    { what: "a text field with several lines", label: "Notes", id: 7, typed: "one\ntwo" },
    { what: "a drop-down that can be typed in", label: "Colour", id: 28, typed: "teal" },
  ])("sends what was typed in $what, once, and still shows it", async ({ label, id, typed }) => {
    const { editing, main, user, box, show, scrollAway, scrollBack, expectSaved } = await setupScrolling();
    await user.clear(box(label));
    await user.type(box(label), typed.replaceAll("\n", "{Enter}"));
    expect(editing.applyEdit).not.toHaveBeenCalled();
    scrollAway();
    await waitFor(() => expect(main.doc).toBe(7));
    expect(editing.applyEdit.mock.calls).toEqual([[6, sent(id, typed)]]);
    // Both before and after the page shows the document that has it.
    await scrollBack();
    expect(box(label)).toHaveValue(typed);
    await act(async () => show(main.doc));
    expect(box(label)).toHaveValue(typed);
    scrollAway();
    await expectSaved(7);
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
  });

  it("sends it when another page is turned to, without continuous scrolling", async () => {
    const { editing, user, scrollTo } = await setupScrolling();
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling }));
    await user.type(await screen.findByLabelText("Your name"), "!");
    expect(editing.applyEdit).not.toHaveBeenCalled();
    // The wheel at the end of the page turns to the next one, and only that one is kept mounted.
    scrollTo(6000);
    act(() => void screen.getByRole("main").dispatchEvent(new WheelEvent("wheel", { deltaY: 100, cancelable: true })));
    expect(screen.queryByLabelText("Your name")).not.toBeInTheDocument();
    await waitFor(() => expect(editing.applyEdit.mock.calls).toEqual([[6, sent(6, "Jane!")]]));
  });

  it("has it saved by Ctrl+S right after", async () => {
    const { editing, user, box, scrollAway, expectSaved } = await setupScrolling();
    await user.type(box("Your name"), "!");
    scrollAway();
    await expectSaved(7);
    expect(editing.applyEdit.mock.calls).toEqual([[6, sent(6, "Jane!")]]);
  });

  it("goes back to what the document has, and says so, when it could not be made", async () => {
    const { editing, user, box, scrollAway, scrollBack } = await setupScrolling();
    editing.applyEdit.mockRejectedValueOnce({ code: "invalidArgument", message: "" });
    await user.type(box("Your name"), "!");
    scrollAway();
    expect(await screen.findByText(t.failed)).toBeInTheDocument();
    await scrollBack();
    expect(box("Your name")).toHaveValue("Jane");
  });

  it.each([
    { what: "was given up with Escape", label: "Your name", keys: "!{Escape}" },
    { what: "was taken back", label: "Your name", keys: "!{Backspace}" },
    { what: "is a password (#864)", label: "Secret", keys: "Pass123" },
    { what: "is nothing", label: "Your name", keys: "{ArrowLeft}" },
  ])("sends nothing when what was typed $what", async ({ label, keys }) => {
    const { editing, user, box, scrollAway, scrollBack } = await setupScrolling();
    await user.type(box(label), keys);
    scrollAway();
    await scrollBack();
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(box("Your name")).toHaveValue("Jane");
  });

  it("does not send again what leaving the field already sent, when both happen at once", async () => {
    const { editing, user, box, expectSaved } = await setupScrolling();
    const name = box("Your name");
    await user.type(name, "!");
    const canvas = screen.getByRole("main");
    // One update of the page for both: the field never shows that it was left.
    act(() => {
      name.blur();
      canvas.scrollTop = 6000;
      canvas.dispatchEvent(new Event("scroll"));
    });
    expect(name).not.toBeInTheDocument();
    await expectSaved(7);
    expect(editing.applyEdit.mock.calls).toEqual([[6, sent(6, "Jane!")]]);
  });
});

describe("resetting the form (B8-02)", () => {
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    return screen.findByRole("menuitem", { name: new RegExp(t.reset.replace("…", "")) });
  };

  it("counts fillable fields, explains undo, and sends resetForm on confirmation", async () => {
    const { editing, user } = await setup({ live: true });
    await user.click(await openMenu(user));
    // FIELDS has 12 widgets: 1 read-only ("Locked") skipped, 2 radio buttons share 1 group -> 10 fields.
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    expect(dialog).toHaveTextContent(t.resetDialog.description(10));
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.confirm }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledWith(5, { kind: "resetForm" }));
    expect(await screen.findByText(t.resetDone)).toBeInTheDocument();
  });

  it("shows the cleared fields, not what was filled in before", async () => {
    const { editing, main, user, box, formsApi, show } = await setup({ live: true });
    formsApi.getPageFields.mockImplementation(async (doc, page) => {
      if (page !== 0) return [];
      return doc === 6 ? FIELDS.map((each) => (each.id === 11 ? { ...each, value: "Yes" } : each)) : FIELDS;
    });
    await user.click(box("I agree"));
    await act(async () => show(main.doc));
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.confirm }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenLastCalledWith(6, { kind: "resetForm" }));
    await act(async () => show(main.doc));
    await waitFor(() => expect(box("I agree")).not.toBeChecked());
  });

  it("can be cancelled without applying an edit", async () => {
    const { editing, user } = await setup();
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.cancel }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t.resetDialog.title })).toBeNull());
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("shows an error hint when resetting fails", async () => {
    const { editing, user } = await setup();
    editing.applyEdit.mockRejectedValueOnce({ code: "internal", message: "" });
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.confirm }));
    expect(await screen.findByText(t.resetFailed)).toBeInTheDocument();
  });

  it("is disabled in the menu when the document has no form", async () => {
    const { user, editing } = await setup({ document: { hasForm: false } });
    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(t.resetNoForm);
    await user.click(item);
    expect(screen.queryByRole("dialog", { name: t.resetDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("is disabled when the author forbids filling in forms", async () => {
    const { editing, user } = await setup({ permissions: { ...ALL_PERMISSIONS, fillForms: false } });
    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.click(item);
    expect(screen.queryByRole("dialog", { name: t.resetDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("explains when a form has only read-only fields and opens no dialog", async () => {
    const { formsApi, editing, user, show } = await setup();
    formsApi.getPageFields.mockImplementation((_doc, page) =>
      Promise.resolve(page === 0 ? [field(24, "Locked", { value: "fixed", readOnly: true })] : []),
    );
    show(6);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await user.click(await openMenu(user));
    expect(await screen.findByText(t.resetEmpty)).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: t.resetDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("can be opened from the command palette with Chinese or English aliases", async () => {
    const { user } = await setup();
    await user.keyboard("{Control>}k{/Control}");
    const input = await screen.findByRole("combobox");
    await user.type(input, "reset form");
    const option = await screen.findByRole("option", { name: new RegExp(t.reset.replace("…", "")) });
    await user.click(option);
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    expect(dialog).toBeInTheDocument();
  });

  it("also clears password field inputs when resetting the form (#864)", async () => {
    const { editing, user, box } = await setup({ live: true });
    const secret = box("Secret");
    await user.type(secret, "Pass123{Enter}");
    expect(secret).toHaveValue("Pass123");
    expect(editing.applyEdit).not.toHaveBeenCalled();

    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.confirm }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledWith(5, { kind: "resetForm" }));
    expect(await screen.findByText(t.resetDone)).toBeInTheDocument();
    expect(box("Secret")).toHaveValue("");
  });

  it("clears a password-only form locally without sending a document edit (#864)", async () => {
    const { formsApi, editing, user, box, show } = await setup({ live: true });
    formsApi.getPageFields.mockImplementation((_doc, page) =>
      Promise.resolve(page === 0 ? [field(27, "Secret", { password: true, value: "Existing" })] : []),
    );
    show(6);
    await waitFor(() => expect(formsApi.getPageFields).toHaveBeenCalledWith(6, 0));
    await waitFor(() => expect(box("Secret")).toHaveValue("Existing"));

    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: t.resetDialog.title });
    expect(dialog).toHaveTextContent(t.resetDialog.description(1));
    await user.click(within(dialog).getByRole("button", { name: t.resetDialog.confirm }));
    expect(await screen.findByText(t.resetDone)).toBeInTheDocument();
    expect(box("Secret")).toHaveValue("");
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });
});

describe("exporting form data (B9-05)", () => {
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    return screen.findByRole("menuitem", { name: new RegExp(t.exportData.replace("…", "")) });
  };

  it("exports form data from the menu and announces the field count in the status bar", async () => {
    const { exportApi, user } = await setup();
    await user.click(await openMenu(user));
    await waitFor(() => expect(exportApi.exportFormData).toHaveBeenCalledWith({ doc: 5 }));
    expect(await screen.findByText(t.exportDone(10))).toBeInTheDocument();
  });

  it("announces truncation when the exported field list or values were truncated", async () => {
    const { exportApi, user } = await setup();
    exportApi.exportFormData.mockResolvedValueOnce({ kind: "written", count: 10000, truncated: true, severalChoices: 0 });
    await user.click(await openMenu(user));
    expect(await screen.findByText(`${t.exportDone(10000)}${t.exportTruncated}`)).toBeInTheDocument();
  });

  it("warns of lists with several choices, which are not in the file", async () => {
    const { exportApi, user } = await setup();
    exportApi.exportFormData.mockResolvedValueOnce({ kind: "written", count: 3, truncated: false, severalChoices: 2 });
    await user.click(await openMenu(user));
    expect(await screen.findByText(`${t.exportDone(3)}${t.exportSeveralChoices(2)}`)).toBeInTheDocument();
    expect(screen.getByRole("status").querySelector("svg")).toBeNull();
  });

  it("says why nothing is exported when every list has several choices, and can be tried again", async () => {
    const { exportApi, user } = await setup();
    exportApi.exportFormData.mockResolvedValueOnce({ kind: "empty", severalChoices: 2 });
    await user.click(await openMenu(user));
    expect(await screen.findByText(t.exportOnlySeveralChoices)).toBeInTheDocument();
    expect(await openMenu(user)).not.toHaveAttribute("aria-disabled", "true");
  });

  it("commits pending field edits before calling exportFormData with the latest doc id", async () => {
    const { editing, exportApi, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    await user.click(await openMenu(user));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledWith(5, expect.objectContaining({ kind: "setFieldValue" })));
    await waitFor(() => expect(exportApi.exportFormData).toHaveBeenCalledWith({ doc: 6 }));
  });

  it("is disabled with reason when the document has no form", async () => {
    const { exportApi, user } = await setup({ document: { hasForm: false } });
    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(t.resetNoForm);
    await user.click(item);
    expect(exportApi.exportFormData).not.toHaveBeenCalled();
  });

  it("is disabled with reason when the author forbids copying", async () => {
    const { exportApi, user } = await setup({ permissions: { ...ALL_PERMISSIONS, copy: false } });
    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.click(item);
    expect(exportApi.exportFormData).not.toHaveBeenCalled();
  });

  it("announces empty and disables the menu item when there are no exportable fields", async () => {
    const { exportApi, user } = await setup();
    exportApi.exportFormData.mockResolvedValueOnce({ kind: "empty", severalChoices: 0 });
    await user.click(await openMenu(user));
    expect(await screen.findByText(t.exportEmpty)).toBeInTheDocument();

    const item = await openMenu(user);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(t.exportNoFields);
  });

  it("shows an error hint when exportFormData fails", async () => {
    const { exportApi, user } = await setup();
    exportApi.exportFormData.mockRejectedValueOnce({ code: "internal", message: "" });
    await user.click(await openMenu(user));
    expect(await screen.findByText(t.exportFailed)).toBeInTheDocument();
  });

  it("can be triggered from the command palette with Chinese or English aliases", async () => {
    const { exportApi, user } = await setup();
    await user.keyboard("{Control>}k{/Control}");
    const input = await screen.findByRole("combobox");
    await user.type(input, "export form data");
    const option = await screen.findByRole("option", { name: new RegExp(t.exportData.replace("…", "")) });
    await user.click(option);
    await waitFor(() => expect(exportApi.exportFormData).toHaveBeenCalledWith({ doc: 5 }));
  });
});

describe("importing form data (B9-05)", () => {
  const text = strings.importFormData;
  const openMenu = async (user: ReturnType<typeof userEvent.setup>) => {
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    return screen.findByRole("menuitem", { name: new RegExp(text.menu.replace("…", "")) });
  };
  const ready: FormDataImportOutcome = {
    kind: "ready",
    import: 7,
    count: 2,
    skipped: {
      unknownField: 1,
      hidden: 0,
      readOnly: 0,
      button: 0,
      signature: 0,
      password: 1,
      invalidValue: 0,
    },
    ignored: 0,
    sourceName: null,
    documentName: "demo.pdf",
    nameMismatch: false,
  };

  it("fills in the form as one edit once confirmed, and says what was left out", async () => {
    const { editing, exportApi, user } = await setup();
    exportApi.pickFormDataImport.mockResolvedValueOnce(ready);
    await user.click(await openMenu(user));
    await waitFor(() => expect(exportApi.pickFormDataImport).toHaveBeenCalledWith({ doc: 5 }));
    const dialog = await screen.findByRole("dialog", { name: text.title });
    expect(dialog).toHaveTextContent(text.readyCount(2));
    expect(editing.applyEdit).not.toHaveBeenCalled();

    await user.click(within(dialog).getByRole("button", { name: text.confirm }));
    expect(editing.applyEdit).toHaveBeenCalledExactlyOnceWith(5, { kind: "importFormData", import: 7 });
    const done =
      text.done(2) + text.doneSkipped(2, [text.skipReasons.unknownField(1), text.skipReasons.password(1)]);
    expect(await screen.findByText(done)).toBeInTheDocument();
  });

  it("commits a value still being typed before the file is read", async () => {
    const { editing, exportApi, user, box } = await setup({ live: true });
    await user.type(box("Your name"), "!");
    await user.click(await openMenu(user));
    await waitFor(() => expect(exportApi.pickFormDataImport).toHaveBeenCalledWith({ doc: 6 }));
    expect(editing.applyEdit).toHaveBeenCalledWith(5, expect.objectContaining({ kind: "setFieldValue" }));
  });

  it("does not open the command palette over the question", async () => {
    const { exportApi, user } = await setup();
    exportApi.pickFormDataImport.mockResolvedValueOnce(ready);
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: text.title });
    await user.keyboard("{Control>}k{/Control}");
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getAllByRole("dialog")).toEqual([dialog]);
  });

  it("changes nothing when no file is chosen or the dialog is closed", async () => {
    const { editing, exportApi, user } = await setup();
    await user.click(await openMenu(user));
    await waitFor(() => expect(exportApi.pickFormDataImport).toHaveBeenCalledOnce());
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    exportApi.pickFormDataImport.mockResolvedValueOnce(ready);
    await user.click(await openMenu(user));
    const dialog = await screen.findByRole("dialog", { name: text.title });
    await user.click(within(dialog).getByRole("button", { name: text.cancel }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("is disabled with reason without a form or the permission to fill one in", async () => {
    for (const [options, reason] of [
      [{ document: { hasForm: false } }, t.resetNoForm],
      [{ permissions: { ...ALL_PERMISSIONS, fillForms: false } }, strings.permissions.notAllowed],
    ] as const) {
      const { exportApi, user } = await setup(options);
      const item = await openMenu(user);
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(reason);
      await user.click(item);
      expect(exportApi.pickFormDataImport).not.toHaveBeenCalled();
      cleanup();
    }
  });

  it("shows an error hint when the file cannot be asked for", async () => {
    const { exportApi, user } = await setup();
    exportApi.pickFormDataImport.mockRejectedValueOnce({ code: "internal", message: "" });
    await user.click(await openMenu(user));
    expect(await screen.findByText(text.failed)).toBeInTheDocument();
  });

  it("can be found in the command palette", async () => {
    const { exportApi, user } = await setup();
    await user.keyboard("{Control>}k{/Control}");
    await user.type(await screen.findByRole("combobox"), "import form data");
    await user.click(await screen.findByRole("option", { name: new RegExp(text.menu.replace("…", "")) }));
    await waitFor(() => expect(exportApi.pickFormDataImport).toHaveBeenCalledWith({ doc: 5 }));
  });
});
