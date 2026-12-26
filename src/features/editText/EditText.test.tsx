import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent, { PointerEventsCheckLevel } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import type { FontsApi } from "@/features/settings/fontsApi";
import { demoDocument } from "@/features/shell/demo";
import type { DocumentPermissions } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { SignatureView } from "@/features/signatures/useSignatures";
import type { EditingApi } from "@/features/thumbnails/api";
import type { PageRenderer } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import {
  LIMITS,
  type DocumentId,
  type EditableLine,
  type EditableLinesPage,
  type FontInfo,
  type PreparedTextLine,
  type PrepareTextLineArgs,
} from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const t = strings.editText;

const line = (id: number, text: string, y0: number, more: Partial<EditableLine> = {}): EditableLine => ({
  id,
  text,
  rect: { x0: 72, y0, x1: 172, y1: y0 + 14 },
  quad: {
    ul: { x: 72, y: y0 },
    ur: { x: 172, y: y0 },
    ll: { x: 72, y: y0 + 14 },
    lr: { x: 172, y: y0 + 14 },
  },
  size: 12,
  color: { r: 0, g: 0, b: 0 },
  font: { name: "Helvetica", bold: false, italic: false, serif: false, monospaced: false },
  room: 400,
  scanned: false,
  refusal: null,
  ...more,
});

const LINES: EditableLine[] = [
  line(0, "Hello World", 100),
  line(1, "Second line", 130, { room: 110 }),
  line(2, "Drawn as pictures", 160, { refusal: "type3Font" }),
];

const FONTS: FontInfo[] = [
  { id: 7, name: "Arial", family: "Arial", bold: false, italic: false, source: "installed" },
  { id: 8, name: "Microsoft JhengHei", family: "Microsoft JhengHei", bold: false, italic: false, source: "installed" },
];

/** What the line's own font sets: no model, as long as the old line. */
const ORIGINAL: PreparedTextLine = { model: null, fontName: "Helvetica", substituted: false, viewOnly: false, width: 95 };

const SIGNED_VIEW: SignatureView = {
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
};

async function setup(
  options: {
    permissions?: DocumentPermissions;
    signatures?: SignatureView;
    getLines?: (doc: DocumentId, pageIndex: number) => Promise<EditableLinesPage>;
    prepare?: (args: PrepareTextLineArgs) => Promise<PreparedTextLine>;
    applyEdit?: EditingApi["applyEdit"];
  } = {},
) {
  const getEditableLines = vi.fn(
    options.getLines ??
      ((_doc: DocumentId, pageIndex: number): Promise<EditableLinesPage> =>
        Promise.resolve(
          pageIndex === 0
            ? { status: "usable", lines: LINES, memoryOcr: false }
            : { status: "usable", lines: [], memoryOcr: false },
        )),
  );
  const prepareTextLine = vi.fn(options.prepare ?? (() => Promise.resolve(ORIGINAL)));
  const editing = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(options.applyEdit ?? (() => Promise.resolve())),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
    getEditableLines,
    prepareTextLine,
  } satisfies EditingApi;
  const fontsApi = {
    getFonts: vi.fn<FontsApi["getFonts"]>(() => Promise.resolve(FONTS)),
    importFont: vi.fn<FontsApi["importFont"]>(() => Promise.resolve({ kind: "cancelled" })),
    removeFont: vi.fn<FontsApi["removeFont"]>(() => Promise.resolve(FONTS)),
    removeAllFonts: vi.fn<FontsApi["removeAllFonts"]>(() => Promise.resolve([])),
  } satisfies FontsApi;
  const renderer: PageRenderer = {
    render: vi.fn(() => ({
      result: Promise.resolve({ width: 10, height: 10, pixels: new Uint8ClampedArray(400) }),
      cancel: vi.fn(),
    })),
  };

  const view = render(
    <ReaderShell
      state={{
        kind: "open",
        document: {
          ...demoDocument,
          doc: 5,
          session: 1,
          permissions: options.permissions ?? ALL_PERMISSIONS,
        },
      }}
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      fontsApi={fontsApi}
      signatures={options.signatures}
      renderer={renderer}
    />,
  );
  const canvas = screen.getByRole("main");
  Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
  Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
  act(() => canvas.dispatchEvent(new Event("scroll")));
  await act(async () => {});

  const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
  return { ...view, editing, fontsApi, user };
}

/** Turns "edit text" on with its toolbar button, if it is off, and opens the editor over the line saying `text`. */
async function editLine(user: ReturnType<typeof userEvent.setup>, text: string) {
  const tool = screen.getByRole("button", { name: t.tool });
  if (tool.getAttribute("aria-pressed") !== "true") await user.click(tool);
  await user.click(await screen.findByRole("button", { name: t.lineLabel(text) }));
  const textbox = await screen.findByRole("textbox", { name: t.editorLabel });
  await waitFor(() => expect(textbox).toHaveFocus());
  return textbox;
}

/**
 * The editor kept itself open to say something: it takes keys again once its commit is done, with
 * the focus back in it (#750: it was disabled while committing).
 */
async function heldOpen() {
  const textbox = screen.getByRole("textbox", { name: t.editorLabel });
  await waitFor(() => expect(textbox).toBeEnabled());
  await waitFor(() => expect(textbox).toHaveFocus());
}

describe("editing a line of the page's text (B7-13, #750)", () => {
  it("is turned on from the toolbar, lists the lines, says why one cannot be edited, and Esc turns it off", async () => {
    const { editing, user } = await setup();

    const button = screen.getByRole("button", { name: t.tool });
    expect(button).toHaveAttribute("aria-pressed", "false");
    await user.click(button);
    expect(button).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => expect(editing.getEditableLines).toHaveBeenCalledWith(5, 0));
    expect(await screen.findByRole("button", { name: t.lineLabel("Hello World") })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: t.modeLabel })).toHaveTextContent(t.modeOn);

    // A line that cannot be edited is listed too, and says why instead of opening an editor.
    const refused = screen.getByRole("button", { name: t.refusedLabel("Drawn as pictures", t.refusals.type3Font) });
    expect(refused).toHaveAttribute("aria-disabled", "true");
    await user.click(refused);
    expect(screen.queryByRole("textbox", { name: t.editorLabel })).toBeNull();
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(t.refusals.type3Font));

    await expectAccessible(document.body);

    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("button", { name: t.lineLabel("Hello World") })).toBeNull());
    expect(button).toHaveAttribute("aria-pressed", "false");
  });

  it("is turned on from the More menu and the command palette too", async () => {
    const { user } = await setup();

    // The "⋯" menu has it next to correcting recognised text.
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: t.tool }));
    await screen.findByRole("button", { name: t.lineLabel("Hello World") });
    fireEvent.keyDown(window, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("button", { name: t.lineLabel("Hello World") })).toBeNull());

    // And the command palette.
    await user.keyboard("{Control>}k{/Control}");
    await user.type(await screen.findByPlaceholderText(strings.commands.palettePlaceholder), "編輯文字");
    await user.click(await screen.findByRole("option", { name: new RegExp(t.tool) }));
    await screen.findByRole("button", { name: t.lineLabel("Hello World") });
  });

  it("puts new words in the line's own font at once, and closes on Esc or unchanged words without asking", async () => {
    const { editing, user } = await setup();
    const textbox = await editLine(user, "Hello World");
    expect(textbox).toHaveValue("Hello World");
    expect(screen.getByText(t.notice)).toBeInTheDocument();
    // No formatting toolbar: the line keeps its font, size and colour.
    expect(screen.queryByRole("toolbar", { name: strings.annotations.textBoxEditor.toolbarLabel })).toBeNull();

    await expectAccessible(document.body);

    // The input method's Enter and Esc are its own.
    fireEvent.compositionStart(textbox);
    fireEvent.keyDown(textbox, { key: "Enter", isComposing: true });
    fireEvent.keyDown(textbox, { key: "Escape", isComposing: true });
    expect(screen.getByRole("textbox", { name: t.editorLabel })).toBeInTheDocument();
    fireEvent.compositionEnd(textbox);

    // Esc cancels, and the line's button has the focus again.
    await user.clear(textbox);
    await user.type(textbox, "Thrown away");
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("textbox", { name: t.editorLabel })).toBeNull());
    await waitFor(() => expect(screen.getByRole("button", { name: t.lineLabel("Hello World") })).toHaveFocus());

    // Only spaces around the words: nothing to do.
    await user.keyboard("{Enter}");
    const again = await screen.findByRole("textbox", { name: t.editorLabel });
    await user.type(again, "   {Enter}");
    await waitFor(() => expect(screen.queryByRole("textbox", { name: t.editorLabel })).toBeNull());
    expect(editing.prepareTextLine).not.toHaveBeenCalled();
    expect(editing.applyEdit).not.toHaveBeenCalled();

    // New words, the gaps between them one space each: one edit, in the line's own font.
    const third = await editLine(user, "Hello World");
    await user.clear(third);
    await user.type(third, "  Hello    Earth {Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect(editing.prepareTextLine).toHaveBeenCalledWith({
      doc: 5,
      page: 0,
      line: 0,
      expected: "Hello World",
      text: "Hello Earth",
      font: null,
    });
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, {
      kind: "editTextLine",
      page: 0,
      line: 0,
      expected: "Hello World",
      text: "Hello Earth",
      model: null,
    });
    await waitFor(() => expect(screen.queryByRole("textbox", { name: t.editorLabel })).toBeNull());
  });

  it("says which font stands in for the line's own, offers the others, and puts the words in on Enter again", async () => {
    const prepare = vi.fn((args: PrepareTextLineArgs): Promise<PreparedTextLine> =>
      Promise.resolve(
        args.font === null
          ? { model: 3, fontName: "Microsoft JhengHei", substituted: true, viewOnly: false, width: 90 }
          : { model: 4, fontName: "Arial", substituted: true, viewOnly: false, width: 80 },
      ),
    );
    const { editing, fontsApi, user } = await setup({ prepare });
    const textbox = await editLine(user, "Hello World");
    await user.clear(textbox);
    await user.type(textbox, "你好 World{Enter}");

    // The editor stays open and says so; nothing is put in yet.
    expect(await screen.findByText(t.substituted("Microsoft JhengHei"))).toBeInTheDocument();
    expect(screen.getByText(t.again)).toBeInTheDocument();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(screen.getByRole("textbox", { name: t.editorLabel })).toBeInTheDocument();

    // The installed fonts are offered.
    const select = await screen.findByRole("combobox", { name: t.font });
    expect(fontsApi.getFonts).toHaveBeenCalled();
    expect(select).toHaveValue("");

    await expectAccessible(document.body);

    // Enter again puts the words in with the font got ready, without getting it ready again.
    await heldOpen();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect(prepare).toHaveBeenCalledTimes(1);
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, {
      kind: "editTextLine",
      page: 0,
      line: 0,
      expected: "Hello World",
      text: "你好 World",
      model: 3,
    });
    await waitFor(() => expect(screen.queryByRole("textbox", { name: t.editorLabel })).toBeNull());

    // Another font chosen: the words are got ready in it, and said again before they go in.
    const next = await editLine(user, "Hello World");
    await user.clear(next);
    await user.type(next, "你好 World{Enter}");
    const fonts = await screen.findByRole("combobox", { name: t.font });
    await user.selectOptions(fonts, "7");
    expect(screen.queryByText(t.again)).toBeNull();
    await user.click(screen.getByRole("button", { name: t.save }));
    await waitFor(() => expect(prepare).toHaveBeenCalledTimes(3));
    expect(prepare).toHaveBeenLastCalledWith(expect.objectContaining({ font: 7, text: "你好 World" }));
    expect(await screen.findByText(t.substituted("Arial"))).toBeInTheDocument();
    // Its button asked from the editor too: the focus is back in it.
    await heldOpen();
    await user.click(screen.getByRole("button", { name: t.save }));
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, expect.objectContaining({ model: 4 }));
  });

  it("says when the new words come out longer than the line, or reach the text on its right", async () => {
    const prepare = vi.fn((args: PrepareTextLineArgs): Promise<PreparedTextLine> => {
      // As in the WebView: the textarea disabled while the words are got ready loses the focus.
      (document.activeElement as HTMLElement | null)?.blur();
      return Promise.resolve({ ...ORIGINAL, width: args.line === 1 ? 150 : 130 });
    });
    const { editing, user } = await setup({ prepare });

    // Longer than the line, with room to spare.
    const first = await editLine(user, "Hello World");
    await user.clear(first);
    await user.type(first, "Hello wide World{Enter}");
    expect(await screen.findByText(t.longer(30))).toBeInTheDocument();
    expect(editing.applyEdit).not.toHaveBeenCalled();
    // No font is offered: the line's own sets the words.
    expect(screen.queryByRole("combobox", { name: t.font })).toBeNull();
    await heldOpen();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));

    // Past the room the line has: the words would reach what lies beyond.
    const second = await editLine(user, "Second line");
    await user.clear(second);
    await user.type(second, "A much longer second line{Enter}");
    expect(await screen.findByText(t.overlaps(50))).toBeInTheDocument();
    await heldOpen();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(2));
  });

  it("checks the words before asking, and keeps the editor open with the reason when it fails", async () => {
    const prepare = vi.fn((args: PrepareTextLineArgs): Promise<PreparedTextLine> =>
      args.text === "No font"
        ? Promise.reject({ code: "fontUnavailable", message: "no installed font" })
        : Promise.resolve(ORIGINAL),
    );
    const { editing, user } = await setup({
      prepare,
      applyEdit: () => Promise.reject({ code: "invalidArgument", message: "the line changed" }),
    });
    const textbox = await editLine(user, "Hello World");

    // Each time the editor says why and takes keys again, with the focus back in it.
    const says = async (text: string) => {
      await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent(text));
      await heldOpen();
    };
    await user.clear(textbox);
    await user.keyboard("{Enter}");
    await says(t.emptyError);
    fireEvent.change(textbox, { target: { value: "Bad\u0007" } });
    await user.keyboard("{Enter}");
    await says(t.controlCharError);
    fireEvent.change(textbox, { target: { value: "a".repeat(LIMITS.maxEditableLineBytes + 1) } });
    await user.keyboard("{Enter}");
    await says(t.tooLongError);
    expect(prepare).not.toHaveBeenCalled();

    // No installed font can set the words.
    fireEvent.change(textbox, { target: { value: "No font" } });
    await user.keyboard("{Enter}");
    await says(t.noFont);
    expect(editing.applyEdit).not.toHaveBeenCalled();

    // The line changed since it was listed.
    fireEvent.change(textbox, { target: { value: "Hello Earth" } });
    await user.keyboard("{Enter}");
    await says(t.changed);
    expect(screen.getByRole("textbox", { name: t.editorLabel })).toBeInTheDocument();
  });

  it("is not offered for a signed document or one whose author forbids changes, and says why", async () => {
    const signed = await setup({ signatures: SIGNED_VIEW });
    const signedButton = screen.getByRole("button", { name: t.tool });
    expect(signedButton).toBeDisabled();
    await signed.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const signedItem = await screen.findByRole("menuitem", { name: new RegExp(t.tool) });
    expect(signedItem).toHaveAttribute("aria-disabled", "true");
    expect(signedItem.textContent).toContain(t.signedBlocked);
    expect(signed.editing.getEditableLines).not.toHaveBeenCalled();
    signed.unmount();

    const locked = await setup({ permissions: { ...ALL_PERMISSIONS, modify: false } });
    expect(screen.getByRole("button", { name: t.tool })).toBeDisabled();
    await locked.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const lockedItem = await screen.findByRole("menuitem", { name: new RegExp(t.tool) });
    expect(lockedItem).toHaveAttribute("aria-disabled", "true");
    expect(lockedItem.textContent).toContain(strings.permissions.notAllowed);
    expect(locked.editing.getEditableLines).not.toHaveBeenCalled();
  });

  it("says why a page cannot be edited, or that it has no text", async () => {
    const cases: [EditableLinesPage | Error, string][] = [
      [{ status: "unusable", reason: "signed" }, t.unusable.signed],
      [{ status: "unusable", reason: "notAllowed" }, t.unusable.notAllowed],
      [{ status: "usable", lines: [], memoryOcr: false }, t.noLines],
      [new Error("worker gone"), t.loadFailed],
    ];
    for (const [answer, said] of cases) {
      const { unmount, user } = await setup({
        getLines: () => (answer instanceof Error ? Promise.reject(answer) : Promise.resolve(answer)),
      });
      await user.click(screen.getByRole("button", { name: t.tool }));
      await waitFor(() => expect(screen.getByRole("region", { name: t.modeLabel })).toHaveTextContent(said));
      expect(screen.queryByRole("button", { name: t.lineLabel("Hello World") })).toBeNull();
      unmount();
    }
  });

  it("explains when OCR is still running, failed, or timed out (#751)", async () => {
    const cases: [EditableLinesPage, string][] = [
      [{ status: "unusable", reason: "ocrWaiting" }, t.unusable.ocrWaiting],
      [{ status: "unusable", reason: "ocrFailed" }, t.unusable.ocrFailed],
      [{ status: "unusable", reason: "ocrTimedOut" }, t.unusable.ocrTimedOut],
    ];
    for (const [answer, said] of cases) {
      const { unmount, user } = await setup({
        getLines: () => Promise.resolve(answer),
      });
      await user.click(screen.getByRole("button", { name: t.tool }));
      await waitFor(() => expect(screen.getByRole("region", { name: t.modeLabel })).toHaveTextContent(said));
      expect(screen.queryByRole("button", { name: t.lineLabel("Hello World") })).toBeNull();
      unmount();
    }
  });

  it("shows the scanned-page background hint, font picker and substitution notice, and explains scanned refusals (#751)", async () => {
    const scannedLines: EditableLine[] = [
      line(0, "Invoice 2026", 100, {
        scanned: true,
        font: { name: "", bold: false, italic: false, serif: false, monospaced: false },
      }),
      line(1, "Bad format", 130, { refusal: "scanImageFormat" }),
      line(2, "Bad layout", 160, { refusal: "scanImageLayout" }),
      line(3, "Tilted line", 190, { refusal: "scanLineSkewed" }),
      line(4, "Huge scan", 220, { refusal: "scanImageTooLarge" }),
    ];
    const prepare = vi.fn(
      (args: PrepareTextLineArgs): Promise<PreparedTextLine> =>
        Promise.resolve({
          model: args.font === 8 ? 12 : 11,
          fontName: args.font === 8 ? "Microsoft JhengHei" : "Arial",
          substituted: true,
          viewOnly: false,
          width: 90,
        }),
    );
    const { editing, fontsApi, user } = await setup({
      getLines: (_doc, pageIndex) =>
        Promise.resolve(
          pageIndex === 0
            ? { status: "usable", lines: scannedLines, memoryOcr: false }
            : { status: "usable", lines: [], memoryOcr: false },
        ),
      prepare,
    });

    await user.click(screen.getByRole("button", { name: t.tool }));

    // Each scanned-page refusal explains why in the status bar.
    for (const [text, reason] of [
      ["Bad format", "scanImageFormat"],
      ["Bad layout", "scanImageLayout"],
      ["Tilted line", "scanLineSkewed"],
      ["Huge scan", "scanImageTooLarge"],
    ] as const) {
      const refused = await screen.findByRole("button", { name: t.refusedLabel(text, t.refusals[reason]) });
      expect(refused).toHaveAttribute("aria-disabled", "true");
      await user.click(refused);
      await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(t.refusals[reason]));
    }

    // Opening a scanned line immediately shows the background hint and the font picker,
    // without the memory-OCR notice when the page already has a 3 Tr text layer.
    await user.click(screen.getByRole("button", { name: t.lineLabel("Invoice 2026") }));
    const textbox = await screen.findByRole("textbox", { name: t.editorLabel });
    expect(screen.getByText(t.scannedBackgroundHint)).toBeInTheDocument();
    expect(screen.queryByText(t.memoryOcrHint)).toBeNull();
    const select = await screen.findByRole("combobox", { name: t.font });
    expect(fontsApi.getFonts).toHaveBeenCalled();
    expect(select).toHaveValue("");

    // Pressing Enter prepares a substituted font and holds open with "已替代：<font>".
    await user.clear(textbox);
    await user.type(textbox, "Invoice 2027{Enter}");
    expect(await screen.findByText(t.substituted("Arial"))).toBeInTheDocument();
    expect(screen.getByText(t.scannedBackgroundHint)).toBeInTheDocument();
    expect(editing.applyEdit).not.toHaveBeenCalled();

    // Pressing Enter again applies the edit with the prepared model.
    await heldOpen();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(editing.applyEdit).toHaveBeenCalledTimes(1));
    expect(editing.applyEdit).toHaveBeenLastCalledWith(5, {
      kind: "editTextLine",
      page: 0,
      line: 0,
      expected: "Invoice 2026",
      text: "Invoice 2027",
      model: 11,
    });
  });

  it("shows the ADR 0037 memory-OCR notice when editing a line on a memory-OCR scanned page (#751)", async () => {
    const ocrLines: EditableLine[] = [
      line(0, "PRIVACY FIRST", 100, {
        scanned: true,
        font: { name: "", bold: false, italic: false, serif: false, monospaced: false },
      }),
    ];
    const { user } = await setup({
      getLines: (_doc, pageIndex) =>
        Promise.resolve(
          pageIndex === 0
            ? { status: "usable", lines: ocrLines, memoryOcr: true }
            : { status: "usable", lines: [], memoryOcr: false },
        ),
    });

    await user.click(screen.getByRole("button", { name: t.tool }));
    await user.click(await screen.findByRole("button", { name: t.lineLabel("PRIVACY FIRST") }));
    await screen.findByRole("textbox", { name: t.editorLabel });
    expect(screen.getByText(t.scannedBackgroundHint)).toBeInTheDocument();
    expect(screen.getByText(t.memoryOcrHint)).toBeInTheDocument();
  });
});
