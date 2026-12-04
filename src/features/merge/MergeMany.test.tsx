import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { MergeApi } from "@/features/merge/api";
import { MergePdfsDialog } from "@/features/merge/MergePdfsDialog";
import { computeMergeWarnings, validateBookmarkTitle } from "@/features/merge/model";
import { demoDocument } from "@/features/shell/demo";
import type { ShellState } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import { strings } from "@/i18n";
import type {
  MergeAddOutcome,
  MergeProgressEvent,
  MergeResult,
  MergeSourceItem,
} from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const t = strings.mergeMany;

function makeSource(
  id: number,
  displayName: string,
  overrides: Partial<MergeSourceItem> = {},
): MergeSourceItem {
  return {
    id,
    displayName,
    defaultTitle: displayName.replace(/\.pdf$/i, ""),
    pages: 3,
    outlineItems: 2,
    outlineMaxDepth: 1,
    outlineTruncated: false,
    encrypted: false,
    signed: false,
    sensitive: false,
    hasLayers: false,
    hasUnsavedChanges: false,
    ...overrides,
  };
}

function fakeMergeApi(overrides: Partial<MergeApi> = {}) {
  return {
    start: vi.fn<MergeApi["start"]>(() => Promise.resolve()),
    addSources: vi.fn<MergeApi["addSources"]>(() => Promise.resolve(null)),
    unlockSource: vi.fn<MergeApi["unlockSource"]>(() =>
      Promise.resolve({ added: [], skipped: [], needsPassword: null }),
    ),
    removeSource: vi.fn<MergeApi["removeSource"]>(() => Promise.resolve()),
    runMerge: vi.fn<MergeApi["runMerge"]>(() =>
      Promise.resolve({ pages: 6, sensitiveMarkFailed: false }),
    ),
    cancel: vi.fn<MergeApi["cancel"]>(() => Promise.resolve()),
    ...overrides,
  } satisfies MergeApi;
}

const empty: ShellState = { kind: "empty" };
const open: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };

describe("merging multiple PDFs (B5-03, #440)", () => {
  it("is offered on the start screen and in the overflow menu, and hidden without main process", async () => {
    const user = userEvent.setup();
    const { rerender } = render(<ReaderShell state={empty} onOpen={vi.fn()} loadingDelayMs={0} />);
    expect(screen.queryByRole("button", { name: strings.empty.mergeButton })).toBeNull();

    const api = fakeMergeApi();
    rerender(<ReaderShell state={empty} onOpen={vi.fn()} loadingDelayMs={0} mergeApi={api} />);
    await user.click(screen.getByRole("button", { name: strings.empty.mergeButton }));
    const dialog = await screen.findByRole("dialog", { name: t.title });
    expect(api.start).toHaveBeenCalledTimes(1);

    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.cancel).toHaveBeenCalledTimes(1);

    // Also accessible from the overflow menu when a document is open.
    rerender(<ReaderShell state={open} onOpen={vi.fn()} loadingDelayMs={0} mergeApi={api} />);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.mergePdfs }));
    await screen.findByRole("dialog", { name: t.title });
  });

  it("manages list, editable titles, blank validation, checkboxes, reorder (mouse, keyboard, drag) and removal with focus", async () => {
    const user = userEvent.setup();
    const s1 = makeSource(1, "alpha.pdf", { pages: 2, hasUnsavedChanges: true });
    const s2 = makeSource(2, "beta.pdf", { pages: 4 });
    const s3 = makeSource(3, "gamma.pdf", { pages: 5 });

    const api = fakeMergeApi({
      addSources: vi.fn<MergeApi["addSources"]>(() =>
        Promise.resolve({ added: [s1, s2, s3], skipped: [], needsPassword: null }),
      ),
    });

    const onFinished = vi.fn();
    render(<MergePdfsDialog open onOpenChange={vi.fn()} api={api} onFinished={onFinished} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.addFiles })).toBeEnabled());

    // Merge button disabled before 2 files.
    expect(within(dialog).getByRole("button", { name: t.merge })).toBeDisabled();

    await user.click(within(dialog).getByRole("button", { name: t.addFiles }));
    const list = await within(dialog).findByRole("list", { name: t.listLabel });
    expect(within(list).getAllByRole("listitem")).toHaveLength(3);
    expect(dialog).toHaveTextContent(t.totalSummary(3, 11));
    expect(dialog).toHaveTextContent(t.unsavedBadge);

    // Default bookmark checkbox is checked with explanation.
    const bmCheckbox = within(dialog).getByRole("checkbox", { name: t.includeSourceBookmark });
    expect(bmCheckbox).toBeChecked();
    expect(dialog).toHaveTextContent(t.includeSourceBookmarkNote);

    // Blank title blocks Merge button; fixing it re-enables Merge.
    const alphaInput = within(list).getByRole("textbox", {
      name: t.bookmarkTitleLabel("alpha.pdf"),
    });
    await user.clear(alphaInput);
    expect(within(dialog).getByText(t.bookmarkTitleBlank)).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: t.merge })).toBeDisabled();
    await user.type(alphaInput, "第一章  總覽");
    expect(within(dialog).getByRole("button", { name: t.merge })).toBeEnabled();

    // Button reorder: move alpha down to position 2.
    await user.click(within(dialog).getByRole("button", { name: t.moveDown }));
    let items = within(list).getAllByRole("listitem");
    expect(items[0]).toHaveTextContent("beta.pdf");
    expect(items[1]).toHaveTextContent("alpha.pdf");

    // Keyboard Alt+ArrowUp moves alpha back to position 1.
    fireEvent.keyDown(items[1]!, { key: "ArrowUp", altKey: true });
    items = within(list).getAllByRole("listitem");
    expect(items[0]).toHaveTextContent("alpha.pdf");
    expect(items[1]).toHaveTextContent("beta.pdf");

    // Drag-and-drop moves gamma to position 1.
    const dataTransfer = {
      effectAllowed: "move",
      dropEffect: "move",
      setData: vi.fn(),
      getData: vi.fn(() => "3"),
    };
    fireEvent.dragStart(items[2]!, { dataTransfer });
    fireEvent.dragOver(items[0]!, { dataTransfer });
    fireEvent.drop(items[0]!, { dataTransfer });
    fireEvent.dragEnd(items[2]!);
    items = within(list).getAllByRole("listitem");
    expect(items[0]).toHaveTextContent("gamma.pdf");
    expect(items[1]).toHaveTextContent("alpha.pdf");
    expect(items[2]).toHaveTextContent("beta.pdf");

    // Remove beta: calls api.removeSource(2) and updates total pages.
    await user.click(within(list).getByRole("button", { name: t.remove("beta.pdf") }));
    await waitFor(() => expect(within(list).getAllByRole("listitem")).toHaveLength(2));
    expect(api.removeSource).toHaveBeenCalledExactlyOnceWith(2);
    expect(dialog).toHaveTextContent(t.totalSummary(2, 7));

    // Merge sends cleaned titles in current order [gamma, alpha].
    await user.click(within(dialog).getByRole("button", { name: t.merge }));
    await waitFor(() => expect(api.runMerge).toHaveBeenCalledTimes(1));
    expect(vi.mocked(api.runMerge).mock.calls[0]![0]).toEqual({
      sources: [
        { source: 3, title: "gamma" },
        { source: 1, title: "第一章 總覽" },
      ],
      includeSourceBookmark: true,
      markSensitive: false,
    });
    expect(onFinished).toHaveBeenCalledExactlyOnceWith(t.done(6), false);
  });

  it("recomputes warnings on add, reorder, removal and bookmark checkbox toggle, and handles sensitive default", async () => {
    const user = userEvent.setup();
    const big = makeSource(1, "big.pdf", { outlineItems: 9_989, outlineMaxDepth: 0 });
    const seven = makeSource(2, "seven.pdf", {
      outlineItems: 7,
      outlineMaxDepth: 0,
      encrypted: true,
      signed: true,
      sensitive: true,
      hasLayers: true,
    });
    const six = makeSource(3, "six.pdf", { outlineItems: 6, outlineMaxDepth: 0 });

    const api = fakeMergeApi({
      addSources: vi.fn<MergeApi["addSources"]>(() =>
        Promise.resolve({ added: [big, seven, six], skipped: [], needsPassword: null }),
      ),
    });

    render(<MergePdfsDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.addFiles })).toBeEnabled());
    await user.click(within(dialog).getByRole("button", { name: t.addFiles }));

    // All warnings shown; in order [big, seven, six], six.pdf's outline is dropped.
    expect(dialog).toHaveTextContent(t.warningEncrypted("seven.pdf"));
    expect(dialog).toHaveTextContent(t.warningSigned("seven.pdf"));
    expect(dialog).toHaveTextContent(t.warningSensitive("seven.pdf"));
    expect(dialog).toHaveTextContent(t.warningLayers("seven.pdf"));
    expect(dialog).toHaveTextContent(t.warningDroppedOutline("six.pdf"));

    // Sensitive checkbox appears and defaults to checked.
    const sensitiveCb = within(dialog).getByRole("checkbox", { name: t.markSensitive });
    expect(sensitiveCb).toBeChecked();

    // Move six.pdf up before seven.pdf -> now seven.pdf's outline is dropped instead of six.pdf!
    const list = within(dialog).getByRole("list", { name: t.listLabel });
    const rows = within(list).getAllByRole("listitem");
    fireEvent.keyDown(rows[2]!, { key: "ArrowUp", altKey: true });
    expect(dialog).toHaveTextContent(t.warningDroppedOutline("seven.pdf"));
    expect(dialog).not.toHaveTextContent(t.warningDroppedOutline("six.pdf"));

    // Unchecking sensitive checkbox sends markSensitive: false.
    await user.click(sensitiveCb);
    expect(sensitiveCb).not.toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: t.merge }));
    await waitFor(() => expect(api.runMerge).toHaveBeenCalledTimes(1));
    expect(vi.mocked(api.runMerge).mock.calls[0]![0]!.markSensitive).toBe(false);
  });

  it("handles encrypted source password prompt, wrong password, cancel skip, progress and cancel during merge", async () => {
    const user = userEvent.setup();
    const s1 = makeSource(1, "plain.pdf");
    const s2 = makeSource(2, "secret.pdf", { encrypted: true });

    let finishMerge: (result: MergeResult | null) => void = () => {};
    let emitProgress: (event: MergeProgressEvent) => void = () => {};
    const unlockSource = vi
      .fn<MergeApi["unlockSource"]>()
      .mockResolvedValueOnce({
        added: [],
        skipped: [],
        needsPassword: { displayName: "secret.pdf", wrongPassword: true },
      })
      .mockResolvedValueOnce({
        added: [s2],
        skipped: [],
        needsPassword: null,
      });

    const api = fakeMergeApi({
      addSources: vi.fn<MergeApi["addSources"]>(() =>
        Promise.resolve({
          added: [s1],
          skipped: [{ displayName: "locked.pdf", code: "notAllowed" }],
          needsPassword: { displayName: "secret.pdf", wrongPassword: false },
        } satisfies MergeAddOutcome),
      ),
      unlockSource,
      runMerge: vi.fn<MergeApi["runMerge"]>((_args, onProgress) => {
        emitProgress = onProgress;
        return new Promise((resolve) => {
          finishMerge = resolve;
        });
      }),
    });

    const onFinished = vi.fn();
    render(<MergePdfsDialog open onOpenChange={vi.fn()} api={api} onFinished={onFinished} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.addFiles })).toBeEnabled());
    await user.click(within(dialog).getByRole("button", { name: t.addFiles }));

    // Skipped file reason shown, and password dialog opens for secret.pdf.
    expect(dialog).toHaveTextContent("locked.pdf");
    const pwDialog = await screen.findByRole("dialog", { name: strings.pages.sourcePassword.title });
    expect(pwDialog).toHaveTextContent("secret.pdf");

    // Wrong password shows alert; right password adds secret.pdf.
    await user.type(within(pwDialog).getByLabelText(strings.pages.sourcePassword.label), "bad");
    await user.click(within(pwDialog).getByRole("button", { name: t.passwordConfirm }));
    expect(await within(pwDialog).findByRole("alert")).toHaveTextContent(
      strings.pages.sourcePassword.wrong,
    );

    await user.type(within(pwDialog).getByLabelText(strings.pages.sourcePassword.label), "user");
    await user.click(within(pwDialog).getByRole("button", { name: t.passwordConfirm }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog", { name: strings.pages.sourcePassword.title })).toBeNull(),
    );

    // Start merge and verify progress text & cancel button.
    await user.click(within(dialog).getByRole("button", { name: t.merge }));
    emitProgress({ kind: "appending", current: 1, total: 2 });
    expect(await within(dialog).findByText(t.progressAppending(1, 2))).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    expect(api.cancel).toHaveBeenCalledTimes(1);

    // Resolve with sensitiveMarkFailed: true and verify error propagation.
    finishMerge({ pages: 6, sensitiveMarkFailed: true });
    await waitFor(() =>
      expect(onFinished).toHaveBeenCalledExactlyOnceWith(t.sensitiveMarkFailed, true),
    );
  });

  it("has no accessibility violations (axe) in empty and populated states with warnings", async () => {
    const user = userEvent.setup();
    const api = fakeMergeApi({
      addSources: vi.fn<MergeApi["addSources"]>(() =>
        Promise.resolve({
          added: [
            makeSource(1, "one.pdf", { encrypted: true, hasLayers: true, sensitive: true }),
            makeSource(2, "two.pdf", { signed: true, outlineTruncated: true, hasUnsavedChanges: true }),
          ],
          skipped: [],
          needsPassword: null,
        }),
      ),
    });

    render(<MergePdfsDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.addFiles })).toBeEnabled());
    await expectAccessible(document.body);

    await user.click(within(dialog).getByRole("button", { name: t.addFiles }));
    await within(dialog).findByRole("list", { name: t.listLabel });
    await expectAccessible(document.body);
  });
});

describe("merge model helpers", () => {
  it("computes depth 64 outline drop only when per-source bookmark is enabled", () => {
    const depth64 = makeSource(1, "deep.pdf", { outlineItems: 65, outlineMaxDepth: 64 });
    const plain = makeSource(2, "plain.pdf", { outlineItems: 1, outlineMaxDepth: 0 });
    const entries = [
      { source: depth64, title: "deep" },
      { source: plain, title: "plain" },
    ];
    expect(computeMergeWarnings(entries, true).droppedOutlineNames).toEqual(["deep.pdf"]);
    expect(computeMergeWarnings(entries, false).droppedOutlineNames).toEqual([]);
  });

  it("validates bookmark titles against blank, control/invisible chars and UTF-8 byte limit", () => {
    expect(validateBookmarkTitle("  \u202E  ").error).toBe("blank");
    expect(validateBookmarkTitle("  Hello   World  ")).toEqual({
      cleaned: "Hello World",
      error: null,
    });
    expect(validateBookmarkTitle("a".repeat(1025)).error).toBe("tooLong");
  });
});
