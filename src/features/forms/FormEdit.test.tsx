// Frontend unit & integration tests for Form Edit Mode, Properties Panel, and Tab Order Panel
// (B7-05, #687, ADR 0030).

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { PointerEventsCheckLevel } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import {
  buildFieldPropertiesPatch,
  draftFromField,
  keyboardMoveFieldRect,
  keyboardResizeFieldRect,
  sortFieldsByPosition,
  validateFieldDraft,
} from "@/features/forms/formEditModel";
import type { FormsApi } from "@/features/forms/source";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { demoDocument } from "@/features/shell/demo";
import type { DocumentPermissions, ShellDocument } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { SignatureView } from "@/features/signatures/useSignatures";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";
import {
  LIMITS,
  type Edit,
  type EditableFormField,
  type FormField,
  type PageFieldProperties,
} from "@/ipc/generated/contract";

const em = strings.forms.editMode;

function makeEditableField(
  id: number,
  overrides: Partial<EditableFormField> = {},
): EditableFormField {
  return {
    id,
    group: id,
    widgetCount: 1,
    kind: "text",
    rect: { x0: 72, y0: 100, x1: 232, y1: 124 },
    hasScript: false,
    password: false,
    name: `Field${id}`,
    ancestorPrefix: "",
    tooltip: `Tooltip ${id}`,
    readOnly: false,
    required: false,
    print: true,
    hidden: false,
    borderColor: { rgb: { r: 0, g: 0, b: 0 } },
    backgroundColor: "transparent",
    borderWidth: 1,
    borderStyle: "solid",
    font: "helvetica",
    fontSize: 12,
    textColor: { rgb: { r: 0, g: 0, b: 0 } },
    defaultValue: "",
    multiline: false,
    maxLen: "unlimited",
    comb: false,
    align: "left",
    doNotScroll: false,
    doNotSpellCheck: false,
    exportValue: null,
    checked: false,
    options: [],
    editable: false,
    ...overrides,
  };
}

function makeFillField(id: number, label: string, value = ""): FormField {
  return {
    id,
    group: id,
    kind: "text",
    rect: { x0: 72, y0: 100, x1: 232, y1: 124 },
    label,
    value,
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
  };
}

describe("formEditModel pure logic (#687)", () => {
  it("buildFieldPropertiesPatch includes only changed properties and preserves untouched Other values", () => {
    const exotic = makeEditableField(10, {
      borderColor: "other",
      backgroundColor: "other",
      borderWidth: null,
      borderStyle: null,
      font: null,
      fontSize: null,
      textColor: "other",
      maxLen: "other",
      align: null,
    });
    const draft = draftFromField(exotic);
    expect(buildFieldPropertiesPatch(exotic, draft)).toEqual({});

    draft.required = true;
    draft.tooltip = "New tip";
    expect(buildFieldPropertiesPatch(exotic, draft)).toEqual({
      required: true,
      tooltip: "New tip",
    });

    // Changing one previously-other property includes only that one
    draft.font = "times";
    expect(buildFieldPropertiesPatch(exotic, draft)).toEqual({
      required: true,
      tooltip: "New tip",
      font: "times",
    });
  });

  it("validateFieldDraft rejects empty, dotted, duplicate, oversized names and invalid comb", () => {
    const a = makeEditableField(1, { name: "Alpha" });
    const b = makeEditableField(2, { name: "Beta" });

    const dEmpty = { ...draftFromField(a), name: "   " };
    expect(validateFieldDraft(a, dEmpty, [a, b])).toBe(em.errors.nameEmpty);

    const dDot = { ...draftFromField(a), name: "Bad.Name" };
    expect(validateFieldDraft(a, dDot, [a, b])).toBe(em.errors.nameDot);

    const dDup = { ...draftFromField(a), name: "Beta" };
    expect(validateFieldDraft(a, dDup, [a, b])).toBe(em.errors.nameDuplicate);

    const dLong = { ...draftFromField(a), name: "x".repeat(LIMITS.maxFieldNameBytes + 1) };
    expect(validateFieldDraft(a, dLong, [a, b])).toBe(em.errors.nameTooLong(LIMITS.maxFieldNameBytes));

    const dComb = { ...draftFromField(a), comb: true, maxLen: "" };
    expect(validateFieldDraft(a, dComb, [a, b])).toBe(em.errors.combNeedsMaxLen);
  });

  it("sortFieldsByPosition orders fields top-to-bottom, left-to-right with row grouping", () => {
    const f1 = makeEditableField(1, { rect: { x0: 300, y0: 102, x1: 400, y1: 126 } });
    const f2 = makeEditableField(2, { rect: { x0: 72, y0: 100, x1: 172, y1: 124 } });
    const f3 = makeEditableField(3, { rect: { x0: 72, y0: 200, x1: 172, y1: 224 } });
    const f4 = makeEditableField(4, { rect: { x0: 200, y0: 50, x1: 300, y1: 74 } });
    expect(sortFieldsByPosition([f1, f2, f3, f4])).toEqual([4, 2, 1, 3]);
  });

  it("keyboardMoveFieldRect and keyboardResizeFieldRect respect 90-degree rotation", () => {
    const page = { widthPt: 600, heightPt: 800 };
    const rect = { x0: 100, y0: 200, x1: 200, y1: 240 };
    // At 90° clockwise rotation, displayed size is 800w x 600h; box 800x600 means 1 px/pt.
    const box = { top: 0, width: 800, height: 600 };
    // Moving screen-right (+10, 0) on a 90°-clockwise rotated page moves toward smaller PDF y.
    const moved = keyboardMoveFieldRect(rect, 10, 0, page, 90, box);
    expect(moved.x0).toBeCloseTo(100, 1);
    expect(moved.y0).toBeCloseTo(190, 1);
    expect(moved.y1).toBeCloseTo(230, 1);

    // Resizing screen-right (+10, 0) on a 90°-clockwise rotated page expands along PDF y (smaller y0).
    const resized = keyboardResizeFieldRect(rect, 10, 0, page, 90, box);
    expect(resized.y1 - resized.y0).toBeCloseTo(50, 1);
    expect(resized.x1 - resized.x0).toBeCloseTo(100, 1);
  });
});

type ShellSetupOptions = {
  permissions?: DocumentPermissions;
  document?: Partial<ShellDocument>;
  fillFields?: FormField[];
  editableResult?: PageFieldProperties;
  signed?: boolean;
  applyEdit?: EditingApi["applyEdit"];
  empty?: boolean;
};

async function setupShell(options: ShellSetupOptions = {}) {
  const {
    permissions = ALL_PERMISSIONS,
    document: docExtra = {},
    fillFields = [makeFillField(10, "Name", "Initial")],
    editableResult = {
      status: "usable",
      fields: [
        makeEditableField(10, { name: "Name", tooltip: "Your name", rect: { x0: 72, y0: 100, x1: 232, y1: 124 } }),
        makeEditableField(20, { name: "HiddenNote", tooltip: "", hidden: true, rect: { x0: 72, y0: 160, x1: 232, y1: 184 } }),
      ],
    },
    signed = false,
    applyEdit,
    empty = false,
  } = options;

  let currentEditableResult = editableResult;
  const editing: EditingApi = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(applyEdit ?? (() => Promise.resolve())),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  };
  const formsApi: FormsApi = {
    getPageFields: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? fillFields : [])),
    getPageFieldProperties: vi.fn((_doc: number, page: number): Promise<PageFieldProperties> =>
      Promise.resolve(page === 0 ? currentEditableResult : { status: "usable", fields: [] }),
    ),
  };
  const signatures: SignatureView | undefined = signed
    ? {
        status: "ready",
        report: {
          signatures: [
            {
              status: "valid",
              signerTrusted: true,
              reason: null,
              fieldName: "Sig1",
              signer: "Alice",
              claimedTime: null,
              certification: null,
            },
          ],
          truncated: false,
          hasDocMdp: false,
        },
      }
    : undefined;

  const makeEl = (docId: number, extra: Partial<ShellDocument> = {}) => (
    <ReaderShell
      state={
        empty
          ? { kind: "empty" }
          : {
              kind: "open",
              document: {
                ...demoDocument,
                doc: docId,
                session: 1,
                pages: [{ widthPt: 600, heightPt: 800 }],
                permissions,
                hasForm: fillFields.length > 0,
                ...docExtra,
                ...extra,
              },
            }
      }
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      formsApi={formsApi}
      signatures={signatures}
    />
  );

  const view = render(makeEl(5));
  const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
  if (!empty) {
    const canvas = screen.getByRole("main");
    Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
    Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
    act(() => canvas.dispatchEvent(new Event("scroll")));
  }

  return {
    editing,
    formsApi,
    user,
    unmount: () => view.unmount(),
    setEditableResult: (next: PageFieldProperties) => {
      currentEditableResult = next;
    },
    rerenderDoc: (docId: number, extra?: Partial<ShellDocument>) => view.rerender(makeEl(docId, extra)),
    openEditFormMenuItem: async () => {
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      return screen.findByRole("menuitem", { name: new RegExp(em.menu) });
    },
  };
}

describe("Form Edit Mode UI (#687)", () => {
  it("disables Edit Form Fields for every blocked condition and explains why", async () => {
    // 1. No document
    {
      const { openEditFormMenuItem, unmount } = await setupShell({ empty: true });
      const item = await openEditFormMenuItem();
      expect(item).toHaveAttribute("aria-disabled", "true");
      unmount();
    }

    // 2. Missing modify permission
    {
      const { openEditFormMenuItem, unmount } = await setupShell({
        permissions: { ...ALL_PERMISSIONS, modify: false },
      });
      const item = await openEditFormMenuItem();
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(em.notAllowed);
      unmount();
    }

    // 3. Missing annotate permission
    {
      const { openEditFormMenuItem, unmount } = await setupShell({
        permissions: { ...ALL_PERMISSIONS, annotate: false },
      });
      const item = await openEditFormMenuItem();
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(em.notAllowed);
      unmount();
    }

    // 4. Signed document
    {
      const { openEditFormMenuItem, unmount } = await setupShell({ signed: true });
      const item = await openEditFormMenuItem();
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(em.signedBlocked);
      unmount();
    }

    // 5. Known XFA finding in SecurityReport
    {
      const { openEditFormMenuItem, unmount } = await setupShell({
        document: {
          findings: [{ kind: "xfa", count: 1 }],
        },
      });
      const item = await openEditFormMenuItem();
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(em.xfaBlocked);
      unmount();
    }
  });

  it("shows the XFA dialog when worker discovers XFA after entering edit mode", async () => {
    const { user, openEditFormMenuItem } = await setupShell({
      fillFields: [],
      editableResult: { status: "unusable", reason: "xfa" },
    });
    await user.click(await openEditFormMenuItem());
    const dialog = await screen.findByRole("dialog", { name: em.xfaDialog.title });
    expect(dialog).toHaveTextContent(em.xfaDialog.description);
    expect(document.querySelector("[data-form-edit-band]")).toBeNull();
  });

  it("allows entering edit mode on a document without a form and creates a field via keyboard center button", async () => {
    const { user, editing, openEditFormMenuItem } = await setupShell({
      fillFields: [],
      document: { hasForm: false },
      editableResult: { status: "usable", fields: [] },
    });
    const item = await openEditFormMenuItem();
    expect(item).not.toHaveAttribute("aria-disabled", "true");
    await user.click(item);

    const band = await screen.findByRole("region", { name: em.modeLabel });
    const textKindBtn = within(band).getByRole("button", { name: em.kinds.text });
    await user.click(textKindBtn);
    expect(textKindBtn).toHaveAttribute("aria-pressed", "true");

    const addCenterBtn = within(band).getByRole("button", { name: em.placeAtCenter });
    await user.click(addCenterBtn);

    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    const [, sentEdit] = (editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0] as [number, Edit];
    expect(sentEdit.kind).toBe("addField");
    if (sentEdit.kind === "addField") {
      expect(sentEdit.fieldKind).toBe("text");
      expect(sentEdit.page).toBe(0);
      expect(sentEdit.rect.x1 - sentEdit.rect.x0).toBeGreaterThanOrEqual(LIMITS.minFieldSidePt);
      expect(sentEdit.rect.y1 - sentEdit.rect.y0).toBeGreaterThanOrEqual(LIMITS.minFieldSidePt);
    }
  });

  it("drags to place a field on the page with dragged coordinates", async () => {
    const { user, editing, openEditFormMenuItem } = await setupShell({
      fillFields: [],
      editableResult: { status: "usable", fields: [] },
    });
    await user.click(await openEditFormMenuItem());
    await user.click(screen.getByRole("button", { name: em.kinds.signature }));

    const overlay = document.querySelector("[data-form-place-page='1']") as HTMLElement;
    expect(overlay).not.toBeNull();
    vi.spyOn(overlay, "getBoundingClientRect").mockReturnValue({
      left: 0,
      top: 0,
      right: 600,
      bottom: 800,
      width: 600,
      height: 800,
      x: 0,
      y: 0,
      toJSON: () => ({}),
    });

    fireEvent.pointerDown(overlay, { button: 0, pointerId: 1, clientX: 60, clientY: 100 });
    fireEvent.pointerMove(overlay, { pointerId: 1, clientX: 260, clientY: 160 });
    fireEvent.pointerUp(overlay, { pointerId: 1, clientX: 260, clientY: 160 });

    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    const [, sentEdit] = (editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0] as [number, Edit];
    expect(sentEdit.kind).toBe("addField");
    if (sentEdit.kind === "addField") {
      expect(sentEdit.fieldKind).toBe("signature");
      expect(sentEdit.rect.x1).toBeGreaterThan(sentEdit.rect.x0);
      expect(sentEdit.rect.y1).toBeGreaterThan(sentEdit.rect.y0);
    }
  });

  it("supports keyboard move, resize, delete, two-step Esc, and returns to fillable fields after exit", async () => {
    const { user, editing, openEditFormMenuItem } = await setupShell();
    // Before edit mode, fillable input is present
    expect(await screen.findByRole("textbox", { name: "Name" })).toBeInTheDocument();

    await user.click(await openEditFormMenuItem());

    // In edit mode, fillable input is replaced by editable field buttons (including hidden field)
    expect(screen.queryByRole("textbox", { name: "Name" })).toBeNull();
    const fieldBtn = await screen.findByRole("button", {
      name: em.fieldOutlineLabel("Name", em.kinds.text, false),
    });
    expect(
      screen.getByRole("button", {
        name: em.fieldOutlineLabel("HiddenNote", em.kinds.text, true),
      }),
    ).toBeInTheDocument();

    await user.click(fieldBtn);
    expect(fieldBtn).toHaveAttribute("aria-pressed", "true");

    // ArrowRight moves 1 pt, Shift+ArrowDown moves 10 pt
    fireEvent.keyDown(fieldBtn, { key: "ArrowRight" });
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    const moveEdit = (editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0]![1] as Edit;
    expect(moveEdit.kind).toBe("moveField");
    if (moveEdit.kind === "moveField") {
      expect(moveEdit.rect.x0).toBeCloseTo(73, 1);
      expect(moveEdit.rect.x1).toBeCloseTo(233, 1);
    }

    // Ctrl+Shift+ArrowRight resizes width by +10 pt
    fireEvent.keyDown(fieldBtn, { key: "ArrowRight", ctrlKey: true, shiftKey: true });
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    const resizeEdit = (editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[1]![1] as Edit;
    expect(resizeEdit.kind).toBe("moveField");
    if (resizeEdit.kind === "moveField") {
      expect(resizeEdit.rect.x1 - resizeEdit.rect.x0).toBeCloseTo(170, 1);
    }

    // Delete removes the selected field
    fireEvent.keyDown(fieldBtn, { key: "Delete" });
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(3));
    expect((editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[2]![1]).toEqual({
      kind: "deleteField",
      field: 10,
    });

    // Re-select, then press Esc once on fieldBtn -> deselects while staying in edit mode;
    // press Esc again on the still-focused deselected fieldBtn -> bubbles and exits edit mode
    await user.click(fieldBtn);
    expect(fieldBtn).toHaveAttribute("aria-pressed", "true");
    fireEvent.keyDown(fieldBtn, { key: "Escape" });
    expect(fieldBtn).toHaveAttribute("aria-pressed", "false");
    expect(document.querySelector("[data-form-edit-band]")).not.toBeNull();

    fireEvent.keyDown(fieldBtn, { key: "Escape" });
    await waitFor(() => expect(document.querySelector("[data-form-edit-band]")).toBeNull());
    // Fillable fields are back
    expect(await screen.findByRole("textbox", { name: "Name" })).toBeInTheDocument();
  });

  it("sends only changed properties, shows warnings, and keeps user inputs intact on validation or worker failure", async () => {
    let shouldFail = true;
    const { user, editing, openEditFormMenuItem } = await setupShell({
      editableResult: {
        status: "usable",
        fields: [
          makeEditableField(10, {
            name: "Amount",
            tooltip: "",
            hasScript: true,
            borderColor: "other",
            font: null,
          }),
          makeEditableField(11, {
            name: "Other",
            tooltip: "Other tip",
          }),
        ],
      },
      applyEdit: () => (shouldFail ? Promise.reject(new Error("duplicate")) : Promise.resolve()),
    });

    await user.click(await openEditFormMenuItem());
    await user.click(
      await screen.findByRole("button", {
        name: em.fieldOutlineLabel("Amount", em.kinds.text, false),
      }),
    );

    const panel = screen.getByRole("complementary", { name: em.panelLabel });
    // Script notice & empty tooltip warning both shown
    expect(panel).toHaveTextContent(em.scriptNotice);
    expect(panel).toHaveTextContent(em.tooltipEmptyWarning);

    // Invalid dotted name: shows inline error, does not call applyEdit, input stays
    const nameInput = within(panel).getByLabelText(em.fields.name);
    await user.clear(nameInput);
    await user.type(nameInput, "Bad.Name");
    await user.click(within(panel).getByRole("button", { name: em.applyProperties }));
    expect(within(panel).getByRole("alert")).toHaveTextContent(em.errors.nameDot);
    expect(nameInput).toHaveValue("Bad.Name");
    expect(editing.applyEdit).not.toHaveBeenCalled();

    // Valid name, but worker rejects: shows error AND preserves input
    await user.clear(nameInput);
    await user.type(nameInput, "TotalAmount");
    await user.click(within(panel).getByRole("button", { name: em.applyProperties }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect(await within(panel).findByRole("alert")).toHaveTextContent(em.errors.applyFailed);
    expect(nameInput).toHaveValue("TotalAmount");

    // Verify ONLY changed property (`name`) was sent in the patch (untouched `font: null` and `borderColor: "other"` omitted)
    expect((editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0]![1]).toEqual({
      kind: "updateField",
      field: 10,
      properties: { name: "TotalAmount" },
    });

    // Now succeed
    shouldFail = false;
    await user.click(within(panel).getByRole("button", { name: em.applyProperties }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
  });

  it("supports Tab Order panel: move up/down and Sort by Position", async () => {
    const { user, editing, openEditFormMenuItem } = await setupShell({
      editableResult: {
        status: "usable",
        fields: [
          makeEditableField(30, { name: "Bottom", rect: { x0: 72, y0: 300, x1: 200, y1: 324 } }),
          makeEditableField(10, { name: "TopRight", rect: { x0: 250, y0: 80, x1: 350, y1: 104 } }),
          makeEditableField(20, { name: "TopLeft", rect: { x0: 72, y0: 80, x1: 172, y1: 104 } }),
        ],
      },
    });

    await user.click(await openEditFormMenuItem());

    const panel = screen.getByRole("complementary", { name: em.panelLabel });
    await user.click(within(panel).getByRole("tab", { name: em.tabOrder }));

    // Move "TopRight" up (swap index 1 and 0 -> [10, 30, 20])
    const moveUpBtn = await within(panel).findByRole("button", {
      name: em.tabOrderPanel.moveUp("TopRight"),
    });
    await user.click(moveUpBtn);
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect((editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0]![1]).toEqual({
      kind: "setTabOrder",
      page: 0,
      fields: [10, 30, 20],
    });

    // Sort by Position -> TopLeft (20), TopRight (10), Bottom (30)
    await user.click(within(panel).getByRole("button", { name: em.tabOrderPanel.sortByPosition }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect((editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[1]![1]).toEqual({
      kind: "setTabOrder",
      page: 0,
      fields: [20, 10, 30],
    });
  });

  it("flushes an in-progress text field value via FieldEdits.whenSettled before entering edit mode", async () => {
    const { user, editing, openEditFormMenuItem } = await setupShell();
    const input = await screen.findByRole("textbox", { name: "Name" });
    await user.clear(input);
    await user.type(input, "TypedValue");
    // Without pressing Enter or blurring manually, open menu and enter Form Edit Mode:
    await user.click(await openEditFormMenuItem());

    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalled());
    expect((editing.applyEdit as ReturnType<typeof vi.fn>).mock.calls[0]![1]).toEqual({
      kind: "setFieldValue",
      page: 0,
      field: 10,
      value: "TypedValue",
    });
    expect(await screen.findByRole("region", { name: em.modeLabel })).toBeInTheDocument();
  });

  it("clears selection when the selected field disappears after a document update", async () => {
    const { user, openEditFormMenuItem, setEditableResult, rerenderDoc } = await setupShell();
    await user.click(await openEditFormMenuItem());

    const fieldBtn = await screen.findByRole("button", {
      name: em.fieldOutlineLabel("Name", em.kinds.text, false),
    });
    await user.click(fieldBtn);
    expect(fieldBtn).toHaveAttribute("aria-pressed", "true");

    // Simulate undo/delete returning a new doc without field 10
    setEditableResult({ status: "usable", fields: [] });
    rerenderDoc(6);

    const panel = screen.getByRole("complementary", { name: em.panelLabel });
    await waitFor(() => expect(panel).toHaveTextContent(em.noSelection));
  });
});
