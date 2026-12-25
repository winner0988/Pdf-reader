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

async function setup(answer: () => Promise<FieldDetection>, applyEdit?: EditingApi["applyEdit"]) {
  const editing: EditingApi = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(applyEdit ?? (() => Promise.resolve())),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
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
          pages: [{ widthPt: 600, heightPt: 800 }],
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
  await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
  await user.click(await screen.findByRole("menuitem", { name: new RegExp(em.menu) }));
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
});
