import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { CreateApi } from "@/features/create/api";
import { ExplorerCreateNotice } from "@/features/create/ExplorerCreateNotice";
import { blankFailure, clipboardFailure, createFailure } from "@/features/create/messages";
import { demoDocument } from "@/features/shell/demo";
import type { ShellState } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import { strings } from "@/i18n";
import { type CreateResult, LIMITS } from "@/ipc/generated/contract";

const t = strings.create;

const never = () => Promise.reject(new Error("not asked for in this test"));

function fakeCreateApi(createPdf: CreateApi["createPdf"], others: Partial<CreateApi> = {}) {
  return {
    createPdf: vi.fn<CreateApi["createPdf"]>(createPdf),
    createBlankPdf: vi.fn<CreateApi["createBlankPdf"]>(others.createBlankPdf ?? never),
    createPdfFromClipboard: vi.fn<CreateApi["createPdfFromClipboard"]>(others.createPdfFromClipboard ?? never),
  } satisfies CreateApi;
}

const made: CreateResult = { pages: 3, kind: "docx" };

function renderShell(state: ShellState, api?: CreateApi) {
  const user = userEvent.setup();
  render(<ReaderShell state={state} onOpen={vi.fn()} loadingDelayMs={0} createApi={api} />);
  return { user };
}

const empty: ShellState = { kind: "empty" };
const open: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };

async function openFromStart(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: strings.empty.createButton }));
  return screen.findByRole("dialog", { name: t.title });
}

describe("making a PDF of files (B3-03)", () => {
  it("is offered on the start screen, and says what can be used and what is only an experiment", async () => {
    const api = fakeCreateApi(() => Promise.resolve(made));
    const { user } = renderShell(empty, api);
    const dialog = await openFromStart(user);

    for (const text of [t.description, ...t.kinds, t.limits, t.experimentalTitle, t.experimental, ...t.privacy]) {
      expect(dialog).toHaveTextContent(text);
    }
    // Nothing is asked of the main process before the user says so.
    expect(api.createPdf).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(api.createPdf).not.toHaveBeenCalled();
  });

  it("is not offered without the main process (demo data)", () => {
    renderShell(empty, undefined);
    expect(screen.queryByRole("button", { name: strings.empty.createButton })).toBeNull();
  });

  it("is in the menu of an open document too, and tells where the PDF is when it is made", async () => {
    const api = fakeCreateApi(() => Promise.resolve(made));
    const { user } = renderShell(open, api);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.createPdf }));
    const dialog = await screen.findByRole("dialog", { name: t.title });

    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(api.createPdf).toHaveBeenCalledExactlyOnceWith();
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.done(3));
  });

  it("is a disabled item in the menu without the main process", async () => {
    const { user } = renderShell(open, undefined);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    expect(await screen.findByRole("menuitem", { name: strings.menu.createPdf })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });

  it("cannot be closed or started again while it works", async () => {
    let finish: (result: CreateResult | null) => void = () => {};
    const api = fakeCreateApi(() => new Promise((resolve) => (finish = resolve)));
    const { user } = renderShell(empty, api);
    const dialog = await openFromStart(user);
    await user.click(within(dialog).getByRole("button", { name: t.start }));

    expect(await within(dialog).findByRole("status")).toHaveTextContent(t.running);
    expect(within(dialog).getByRole("button", { name: t.start })).toBeDisabled();
    expect(within(dialog).getByRole("button", { name: t.cancel })).toBeDisabled();
    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: t.title })).toBeInTheDocument();

    finish({ pages: 1, kind: "text" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });

  it("stays open when the system's dialog is closed, and says why it failed", async () => {
    let answer: () => Promise<CreateResult | null> = () => Promise.resolve(null);
    const api = fakeCreateApi(() => answer());
    const { user } = renderShell(empty, api);
    const dialog = await openFromStart(user);

    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.start })).toBeEnabled());
    expect(within(dialog).queryByRole("alert")).toBeNull();

    answer = () => Promise.reject({ code: "corrupted", message: "" });
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.failures.corrupted!);

    // Another try starts without the last reason.
    answer = () => Promise.resolve(null);
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await waitFor(() => expect(within(dialog).queryByRole("alert")).toBeNull());

    // The reason is gone when the dialog is opened again.
    answer = () => Promise.reject({ code: "limitExceeded", message: "" });
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(await within(dialog).findByRole("alert")).toBeInTheDocument();
    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    await user.click(screen.getByRole("button", { name: strings.empty.createButton }));
    expect(within(await screen.findByRole("dialog", { name: t.title })).queryByRole("alert")).toBeNull();
  });
});

describe("making a PDF of blank pages (B10-02)", () => {
  const b = strings.createBlank;

  async function openBlank(user: ReturnType<typeof userEvent.setup>) {
    await user.click(screen.getByRole("button", { name: strings.empty.createBlankButton }));
    return screen.findByRole("dialog", { name: b.title });
  }

  it("asks for the size, the way round and the number of pages, and sends just those", async () => {
    const api = fakeCreateApi(never, { createBlankPdf: () => Promise.resolve({ pages: 12, kind: null }) });
    const { user } = renderShell(open, api);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.createBlankPdf }));
    const dialog = await screen.findByRole("dialog", { name: b.title });

    // One upright A4 page, until something else is chosen.
    expect(within(dialog).getByLabelText(b.size)).toHaveValue("a4");
    expect(within(dialog).getByRole("radio", { name: b.orientations.portrait })).toBeChecked();
    expect(within(dialog).getByLabelText(b.pages)).toHaveValue(1);

    await user.selectOptions(within(dialog).getByLabelText(b.size), b.sizes.legal);
    await user.click(within(dialog).getByRole("radio", { name: b.orientations.landscape }));
    await user.clear(within(dialog).getByLabelText(b.pages));
    await user.type(within(dialog).getByLabelText(b.pages), "12");
    expect(api.createBlankPdf).not.toHaveBeenCalled();
    await user.click(within(dialog).getByRole("button", { name: b.start }));

    expect(api.createBlankPdf).toHaveBeenCalledExactlyOnceWith({ size: "legal", orientation: "landscape", pages: 12 });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.done(12));
  });

  it("takes no number of pages that a document cannot have", async () => {
    const api = fakeCreateApi(never, { createBlankPdf: () => Promise.resolve(null) });
    const { user } = renderShell(empty, api);
    const dialog = await openBlank(user);
    const pages = within(dialog).getByLabelText(b.pages);
    const start = within(dialog).getByRole("button", { name: b.start });
    expect(pages).toHaveAccessibleDescription(b.pagesNote(LIMITS.maxBlankPages));

    for (const wrong of ["0", String(LIMITS.maxBlankPages + 1), "1.5", "-1", "1e2"]) {
      await user.clear(pages);
      await user.type(pages, wrong);
      expect(pages, wrong).toBeInvalid();
      expect(start, wrong).toBeDisabled();
      await user.type(pages, "{Enter}");
    }
    await user.clear(pages);
    expect(start).toBeDisabled();
    expect(api.createBlankPdf).not.toHaveBeenCalled();

    // The most there may be, started with the keyboard.
    await user.type(pages, `${LIMITS.maxBlankPages}{Enter}`);
    expect(api.createBlankPdf).toHaveBeenCalledExactlyOnceWith({
      size: "a4",
      orientation: "portrait",
      pages: LIMITS.maxBlankPages,
    });
  });

  it("keeps what was chosen when the save dialog is closed, says why it failed, and starts over later", async () => {
    let answer: () => Promise<CreateResult | null> = () => Promise.resolve(null);
    const api = fakeCreateApi(never, { createBlankPdf: () => answer() });
    const { user } = renderShell(empty, api);
    const dialog = await openBlank(user);
    await user.selectOptions(within(dialog).getByLabelText(b.size), "a5");
    const start = within(dialog).getByRole("button", { name: b.start });
    await user.click(start);
    await waitFor(() => expect(start).toBeEnabled());
    expect(within(dialog).getByLabelText(b.size)).toHaveValue("a5");
    expect(within(dialog).queryByRole("alert")).toBeNull();

    answer = () => Promise.reject({ code: "unreadable", message: "" });
    await user.click(start);
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(b.failures.unreadable!);

    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    const again = await openBlank(user);
    expect(within(again).getByLabelText(b.size)).toHaveValue("a4");
    expect(within(again).queryByRole("alert")).toBeNull();
  });

  it("cannot be closed or started again while it works", async () => {
    let finish: (result: CreateResult | null) => void = () => {};
    const api = fakeCreateApi(never, { createBlankPdf: () => new Promise((resolve) => (finish = resolve)) });
    const { user } = renderShell(empty, api);
    const dialog = await openBlank(user);
    await user.click(within(dialog).getByRole("button", { name: b.start }));
    expect(await within(dialog).findByRole("status")).toHaveTextContent(t.running);
    expect(within(dialog).getByRole("button", { name: b.start })).toBeDisabled();
    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: b.title })).toBeInTheDocument();
    finish({ pages: 1, kind: null });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.createBlankPdf).toHaveBeenCalledTimes(1);
  });
});

describe("making a PDF of what was copied (B10-02)", () => {
  const c = strings.createClipboard;

  it("asks the main process once, when the command is chosen, and not before", async () => {
    let finish: (result: CreateResult | null) => void = () => {};
    const api = fakeCreateApi(never, {
      createPdfFromClipboard: () => new Promise((resolve) => (finish = resolve)),
    });
    const { user } = renderShell(open, api);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const item = await screen.findByRole("menuitem", { name: strings.menu.createPdfFromClipboard });
    expect(api.createPdfFromClipboard).not.toHaveBeenCalled();
    await user.click(item);

    const dialog = await screen.findByRole("dialog", { name: c.title });
    expect(dialog).toHaveTextContent(c.description);
    expect(within(dialog).getByRole("status")).toHaveTextContent(t.running);
    await user.keyboard("{Escape}");
    expect(screen.getByRole("dialog", { name: c.title })).toBeInTheDocument();

    finish({ pages: 2, kind: "text" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.createPdfFromClipboard).toHaveBeenCalledExactlyOnceWith();
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.done(2));
  });

  it("says why there is no PDF, tries again when told to, and goes away when the save dialog is closed", async () => {
    let answer: () => Promise<CreateResult | null> = () => Promise.reject({ code: "clipboardEmpty", message: "" });
    const api = fakeCreateApi(never, { createPdfFromClipboard: () => answer() });
    const { user } = renderShell(empty, api);
    await user.click(screen.getByRole("button", { name: strings.empty.createFromClipboardButton }));
    const dialog = await screen.findByRole("dialog", { name: c.title });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(strings.error.messages.clipboardEmpty);

    answer = () => Promise.reject({ code: "corrupted", message: "" });
    await user.click(within(dialog).getByRole("button", { name: c.again }));
    await waitFor(() => expect(within(dialog).getByRole("alert")).toHaveTextContent(c.failures.corrupted!));

    answer = () => Promise.resolve(null);
    await user.click(within(dialog).getByRole("button", { name: c.again }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(api.createPdfFromClipboard).toHaveBeenCalledTimes(3);
  });

  it("is, like blank pages, not offered without the main process (demo data)", async () => {
    const { user } = renderShell(open, undefined);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    for (const name of [strings.menu.createBlankPdf, strings.menu.createPdfFromClipboard]) {
      expect(await screen.findByRole("menuitem", { name })).toHaveAttribute("aria-disabled", "true");
    }
  });
});

describe("why a PDF could not be made", () => {
  it("does not speak of files where there are none", () => {
    for (const failure of [blankFailure, clipboardFailure]) {
      for (const code of ["unreadable", "workerTimeout", "workerCrashed"] as const) {
        expect(failure({ code, message: "" })).not.toContain("檔案");
      }
      expect(failure({ code: "cancelled", message: "" })).toBe(t.failed);
      expect(failure(null)).toBe(strings.error.messages.internal);
    }
    expect(clipboardFailure({ code: "clipboardInUse", message: "" })).toBe(strings.error.messages.clipboardInUse);
  });

  it("has a text for the codes that mean something here, and the general one for the others", () => {
    expect(createFailure({ code: "invalidArgument", message: "" })).toBe(t.failures.invalidArgument);
    expect(createFailure({ code: "tooLarge", message: "" })).toBe(t.failures.tooLarge);
    expect(createFailure({ code: "workerTimeout", message: "" })).toBe(t.failures.workerTimeout);
    // The general text of a code the dialog does not say anything special about.
    expect(createFailure({ code: "diskFull", message: "" })).toBe(strings.error.messages.diskFull);
    expect(createFailure({ code: "readOnly", message: "" })).toBe(strings.error.messages.readOnly);
    // No code, a code without text, and something that is not an error at all.
    expect(createFailure({ code: "cancelled", message: "" })).toBe(t.failed);
    expect(createFailure(new Error("boom"))).toBe(strings.error.messages.internal);
    expect(createFailure(null)).toBe(strings.error.messages.internal);
  });
});

describe("Explorer context menu PDF creation status (B5-13)", () => {
  it("shows collecting count, creating progress, completion, failure, and dismiss button", async () => {
    const user = userEvent.setup();
    const onDismiss = vi.fn();

    const { rerender } = render(
      <ExplorerCreateNotice status={{ phase: "collecting", count: 3, skipped: 0 }} onDismiss={onDismiss} />,
    );
    expect(screen.getByRole("status")).toHaveTextContent(t.explorerCollecting(3, 0));
    expect(screen.queryByRole("button", { name: strings.open.dismissNotice })).toBeNull();

    rerender(<ExplorerCreateNotice status={{ phase: "collecting", count: 2, skipped: 1 }} onDismiss={onDismiss} />);
    expect(screen.getByRole("status")).toHaveTextContent(t.explorerCollecting(2, 1));

    rerender(<ExplorerCreateNotice status={{ phase: "creating", count: 2, skipped: 1 }} onDismiss={onDismiss} />);
    expect(screen.getByRole("status")).toHaveTextContent(t.explorerCreating(2));
    expect(screen.queryByRole("button", { name: strings.open.dismissNotice })).toBeNull();

    rerender(<ExplorerCreateNotice status={{ phase: "done", pages: 2, skipped: 0 }} onDismiss={onDismiss} />);
    expect(screen.getByRole("status")).toHaveTextContent(t.done(2));

    rerender(<ExplorerCreateNotice status={{ phase: "done", pages: 2, skipped: 1 }} onDismiss={onDismiss} />);
    expect(screen.getByRole("status")).toHaveTextContent(t.explorerDoneSkipped(2, 1));
    await user.click(screen.getByRole("button", { name: strings.open.dismissNotice }));
    expect(onDismiss).toHaveBeenCalledTimes(1);

    rerender(<ExplorerCreateNotice status={{ phase: "failed", code: "corrupted" }} onDismiss={onDismiss} />);
    expect(screen.getByRole("alert")).toHaveTextContent(t.failures.corrupted!);

    rerender(<ExplorerCreateNotice status={{ phase: "idle" }} onDismiss={onDismiss} />);
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
