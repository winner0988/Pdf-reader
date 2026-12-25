// Suggested form fields in the reader (B9-09, #929): looking for them, choosing, adding and
// giving up.

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { PointerEventsCheckLevel } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { addFieldsEdit, newFieldOf } from "@/features/forms/fieldDetection";
import type { FormsApi } from "@/features/forms/source";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { demoDocument } from "@/features/shell/demo";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";
import type { DetectedField, FieldDetection } from "@/ipc/generated/contract";

const em = strings.forms.editMode;
const d = em.detect;

const NAME: DetectedField = {
  kind: "text",
  rect: { x0: 110, y0: 75, x1: 300, y1: 94 },
  name: "姓名",
  label: "姓名：",
};
const AGREE: DetectedField = {
  kind: "checkbox",
  rect: { x0: 72, y0: 186, x1: 82, y1: 196 },
  name: "Check1",
  label: "",
};

describe("the edit made of the suggestions (#929)", () => {
  it("draws nothing over the page's own lines and takes the label as the tooltip", () => {
    const { properties, ...place } = newFieldOf(NAME);
    expect(place).toEqual({ fieldKind: "text", rect: NAME.rect });
    expect(properties).toMatchObject({ name: "姓名", tooltip: "姓名：", borderWidth: 0, multiline: false, fontSize: 12 });
    expect(properties.borderColor).toBeUndefined();
    expect(properties.backgroundColor).toBeUndefined();
    expect(newFieldOf(AGREE).properties.tooltip).toBeUndefined();
  });

  it("lets a tall box take several lines and a low one a smaller font", () => {
    const tall = { ...NAME, rect: { ...NAME.rect, y1: 175 } };
    expect(newFieldOf(tall).properties).toMatchObject({ multiline: true, fontSize: 12 });
    const low = { ...NAME, rect: { ...NAME.rect, y1: 85 } };
    expect(newFieldOf(low).properties).toMatchObject({ multiline: false, fontSize: 7 });
  });

  it("has only what is ticked, and is nothing when nothing is", () => {
    const review = { doc: 5, page: 2, fields: [NAME, AGREE], unticked: new Set([0]) };
    expect(addFieldsEdit(review)).toEqual({ kind: "addFields", page: 2, fields: [newFieldOf(AGREE)] });
    expect(addFieldsEdit({ ...review, unticked: new Set([0, 1]) })).toBeNull();
  });
});

async function enterMode(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
  await user.click(await screen.findByRole("menuitem", { name: new RegExp(em.menu) }));
}

async function setup(answer: () => Promise<FieldDetection>, applyEdit?: EditingApi["applyEdit"], pages = 1) {
  const editing: EditingApi = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(applyEdit ?? (() => Promise.resolve())),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
    getEditableLines: () => new Promise(() => {}),
    prepareTextLine: () => new Promise(() => {}),
  };
  const detectFormFields = vi.fn(answer);
  const formsApi: FormsApi = {
    getPageFields: () => Promise.resolve([]),
    getPageFieldProperties: () => Promise.resolve({ status: "usable", fields: [] }),
    detectFormFields,
  };
  const shell = (doc: number) => (
    <ReaderShell
      state={{
        kind: "open",
        document: {
          ...demoDocument,
          doc,
          session: 1,
          pages: Array.from({ length: pages }, () => ({ widthPt: 600, heightPt: 800 })),
          permissions: ALL_PERMISSIONS,
          hasForm: false,
        },
      }}
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      formsApi={formsApi}
    />
  );
  const view = render(shell(5));
  const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
  const canvas = screen.getByRole("main");
  Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
  Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
  act(() => canvas.dispatchEvent(new Event("scroll")));
  await enterMode(user);
  await user.click(await screen.findByRole("button", { name: d.button }));
  return { editing, detectFormFields, user, changeDocument: (doc: number) => view.rerender(shell(doc)) };
}

const both = () => Promise.resolve<FieldDetection>({ found: [NAME, AGREE] });
const panel = () => screen.findByRole("complementary", { name: d.title(1, 2) });
const tick = (name: string, kind: "text" | "checkbox") =>
  screen.getByRole("checkbox", { name: d.fieldLabel(name, em.kinds[kind]) });

describe("looking for form fields (#929)", () => {
  it("shows what was found and writes nothing before it is accepted, in one edit", async () => {
    const { editing, detectFormFields, user } = await setup(both);
    const list = await panel();
    expect(detectFormFields).toHaveBeenCalledExactlyOnceWith(5, 0);
    expect(within(list).getByRole("heading")).toHaveFocus();
    expect(document.querySelectorAll("[data-detected-field]")).toHaveLength(2);
    expect(editing.applyEdit).not.toHaveBeenCalled();

    await user.click(within(list).getByRole("button", { name: d.accept(2) }));
    expect(editing.applyEdit).toHaveBeenCalledExactlyOnceWith(5, {
      kind: "addFields",
      page: 0,
      fields: [newFieldOf(NAME), newFieldOf(AGREE)],
    });
    await waitFor(() => expect(list).not.toBeInTheDocument());
  });

  it("leaves out what is unticked in the list or on the page", async () => {
    const { editing, user } = await setup(both);
    const list = await panel();
    const outline = document.querySelector("[data-detected-field='姓名']")!;
    expect(outline).toHaveAttribute("aria-pressed", "true");
    await user.click(tick("姓名", "text"));
    expect(outline).toHaveAttribute("aria-pressed", "false");
    await user.click(document.querySelector("[data-detected-field='Check1']")!);
    expect(tick("Check1", "checkbox")).not.toBeChecked();
    expect(within(list).getByRole("button", { name: d.accept(0) })).toBeDisabled();
    await user.click(within(list).getByRole("button", { name: d.tickAll }));
    await user.click(tick("Check1", "checkbox"));
    await user.click(within(list).getByRole("button", { name: d.accept(1) }));
    expect(editing.applyEdit).toHaveBeenCalledExactlyOnceWith(5, {
      kind: "addFields",
      page: 0,
      fields: [newFieldOf(NAME)],
    });
  });

  it("changes nothing on cancel or Esc, and stays in form edit mode", async () => {
    const { editing, user } = await setup(both);
    await user.click(within(await panel()).getByRole("button", { name: d.cancel }));
    expect(document.querySelector("[data-detected-field]")).toBeNull();
    await user.click(screen.getByRole("button", { name: d.button }));
    await panel();
    await user.keyboard("{Escape}");
    expect(document.querySelector("[data-detected-field]")).toBeNull();
    expect(document.querySelector("[data-form-edit-band]")).not.toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("drops the suggestions when the document changes", async () => {
    const { changeDocument } = await setup(both);
    await panel();
    changeDocument(6);
    expect(document.querySelector("[data-detected-field]")).toBeNull();
    expect(screen.getByRole("button", { name: d.button })).toBeEnabled();
  });

  it("does not show an answer that comes after the mode was left", async () => {
    let answer: (result: FieldDetection) => void = () => {};
    const { user } = await setup(() => new Promise((resolve) => (answer = resolve)));
    expect(screen.getByRole("button", { name: d.working })).toBeDisabled();
    await user.click(screen.getAllByRole("button", { name: em.exitMode })[0]!);
    await act(async () => answer({ found: [NAME, AGREE] }));
    expect(document.querySelector("[data-detected-field]")).toBeNull();
    expect(document.querySelector("[data-form-edit-band]")).toBeNull();
  });

  it.each([
    ["nothing", () => Promise.resolve<FieldDetection>({ found: [] }), d.none],
    ["too much", () => Promise.resolve<FieldDetection>("tooComplex"), d.tooComplex],
    ["an error", () => Promise.reject(new Error("x")), d.failed],
    ["a signed document", () => Promise.resolve<FieldDetection>({ unusable: "signed" }), em.signedBlocked],
  ])("says so when the answer is %s", async (_, answer, message) => {
    await setup(answer);
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(document.querySelector("[data-detected-field]")).toBeNull();
  });

  it("keeps the choice when adding fails", async () => {
    const { user } = await setup(both, () => Promise.reject({ code: "internal", message: "x" }));
    const list = await panel();
    await user.click(tick("姓名", "text"));
    await user.click(within(list).getByRole("button", { name: d.accept(1) }));
    expect(await screen.findByText(d.addFailed)).toBeInTheDocument();
    expect(tick("姓名", "text")).not.toBeChecked();
  });

  it("gives the keyboard back to the button after cancel, Esc and adding", async () => {
    const { user } = await setup(both);
    const button = () => screen.getByRole("button", { name: d.button });
    await user.click(within(await panel()).getByRole("button", { name: d.cancel }));
    await waitFor(() => expect(button()).toHaveFocus());
    await user.keyboard("{Enter}");
    await panel();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(button()).toHaveFocus());
    await user.keyboard("{Enter}");
    await user.click(within(await panel()).getByRole("button", { name: d.accept(2) }));
    await waitFor(() => expect(button()).toHaveFocus());
  });

  it("does not take the keyboard from where the user has gone meanwhile", async () => {
    const { changeDocument } = await setup(both);
    const list = await panel();
    const elsewhere = screen.getByRole("button", { name: strings.toolbar.more });
    act(() => elsewhere.focus());
    changeDocument(6);
    expect(list).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: d.button })).toBeEnabled();
    expect(elsewhere).toHaveFocus();
  });

  it("gives the keyboard back only when the fields are added, if the document changes first", async () => {
    let done: () => void = () => {};
    const { changeDocument, user } = await setup(both, () => new Promise((resolve) => (done = resolve)));
    const list = await panel();
    await user.click(within(list).getByRole("button", { name: d.accept(2) }));
    changeDocument(6);
    expect(list).not.toBeInTheDocument();
    const button = screen.getByRole("button", { name: d.button });
    expect(button).toBeDisabled();
    await act(async () => done());
    await waitFor(() => expect(button).toHaveFocus());
  });

  it("does not come back when the mode is left for editing text and entered again", async () => {
    const { user } = await setup(both);
    await panel();
    await user.click(screen.getByRole("button", { name: strings.editText.tool }));
    expect(document.querySelector("[data-form-edit-band]")).toBeNull();
    await enterMode(user);
    expect(await screen.findByRole("button", { name: d.button })).toBeEnabled();
    expect(document.querySelector("[data-detected-field]")).toBeNull();
  });

  it("drops an answer from before the mode was left, also when it is entered again", async () => {
    let answer: (result: FieldDetection) => void = () => {};
    const { user } = await setup(() => new Promise((resolve) => (answer = resolve)));
    await user.click(screen.getAllByRole("button", { name: em.exitMode })[0]!);
    await enterMode(user);
    expect(await screen.findByRole("button", { name: d.button })).toBeEnabled();
    await act(async () => answer({ found: [NAME, AGREE] }));
    expect(document.querySelector("[data-detected-field]")).toBeNull();
  });

  it("says nothing of a document that has changed since", async () => {
    let answer: (result: FieldDetection) => void = () => {};
    const { changeDocument } = await setup(() => new Promise((resolve) => (answer = resolve)));
    changeDocument(6);
    await act(async () => answer({ found: [] }));
    expect(screen.queryByText(d.none)).toBeNull();
    expect(screen.getByRole("button", { name: d.button })).toBeEnabled();
  });

  it("adds once and lets nothing be changed meanwhile", async () => {
    let done: () => void = () => {};
    const { editing, user } = await setup(both, () => new Promise((resolve) => (done = resolve)));
    const list = await panel();
    const accept = within(list).getByRole("button", { name: d.accept(2) });
    await user.click(accept);
    expect(accept).toBeDisabled();
    expect(within(list).getByRole("button", { name: d.cancel })).toBeDisabled();
    expect(tick("姓名", "text")).toBeDisabled();
    expect(document.querySelector("[data-detected-field='姓名']")).toBeDisabled();
    await user.click(accept);
    expect(editing.applyEdit).toHaveBeenCalledOnce();
    await act(async () => done());
    await waitFor(() => expect(list).not.toBeInTheDocument());
  });

  it("outlines them on their own page only, and offers no other new field meanwhile", async () => {
    await setup(both, undefined, 2);
    await panel();
    expect(document.querySelectorAll("[data-page-editable-fields]")).toHaveLength(2);
    expect(document.querySelectorAll("[data-detected-fields]")).toHaveLength(1);
    expect(document.querySelector("[data-form-kind='text']")).toBeDisabled();
  });

  it("says to save first when there is no room for another step", async () => {
    const { user } = await setup(both, () => Promise.reject({ code: "limitExceeded", message: "x" }));
    await user.click(within(await panel()).getByRole("button", { name: d.accept(2) }));
    expect(await screen.findByText(strings.pages.saveFirst)).toBeInTheDocument();
  });
});
