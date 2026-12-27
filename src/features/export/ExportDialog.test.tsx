import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { ExportApi } from "@/features/export/api";
import { demoDocument } from "@/features/shell/demo";
import type { OutlineView } from "@/features/outline/tree";
import type { DocumentPermissions, ShellDocument, ShellState } from "@/features/shell/model";
import { ExportDialog } from "@/features/export/ExportDialog";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";
import { LIMITS } from "@/ipc/generated/contract";
import type { ExportDone, OcrProgress, OutlineItem } from "@/ipc/generated/contract";

const t = strings.export;
const DONE: ExportDone = { scansNotRecognised: 0, splitFiles: 0, splitFilesOverSize: 0 };

/** An export that finishes, fails or reports progress when the test says so. */
function fakeExportApi() {
  let finish: (exported: ExportDone | null) => void = () => {};
  let fail: (error: unknown) => void = () => {};
  let progress: (done: number, total: number) => void = () => {};
  const api = {
    exportPages: vi.fn<ExportApi["exportPages"]>((_doc, _pages, _format, onProgress) => {
      progress = onProgress;
      return {
        request: 42,
        done: new Promise<ExportDone | null>((resolve, reject) => {
          finish = resolve;
          fail = reject;
        }),
      };
    }),
    cancel: vi.fn<ExportApi["cancel"]>(() => Promise.resolve()),
  } satisfies ExportApi;
  return {
    api,
    finish: (exported: ExportDone | null) => act(() => finish(exported)),
    fail: (error: unknown) => act(() => fail(error)),
    progress: (done: number, total: number) => act(() => progress(done, total)),
  };
}

function renderShell(exportApi: ExportApi, permissions?: DocumentPermissions, document: Partial<ShellDocument> = {}) {
  const state: ShellState = {
    kind: "open",
    document: { ...demoDocument, doc: 5, ...(permissions ? { permissions } : {}), ...document },
  };
  const user = userEvent.setup();
  render(<ReaderShell state={state} onOpen={vi.fn()} loadingDelayMs={0} exportApi={exportApi} />);
  return { user };
}

async function openExport(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
  await user.click(await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.export}`) }));
  return screen.findByRole("dialog", { name: t.title });
}

const statusText = () => screen.getByRole("contentinfo").textContent ?? "";

describe("export (B2-04)", () => {
  it("exports the text of every page by default, and says how many", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    await user.click(within(dialog).getByRole("button", { name: t.start }));
    const pages = demoDocument.pages.map((_, index) => index);
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, pages, { kind: "text" }, expect.any(Function));

    await fake.finish(DONE);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(statusText()).toContain(t.done(pages.length));
  });

  it("exports chosen pages as PNG at the chosen resolution, shows progress and can stop", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    await user.click(within(dialog).getByRole("radio", { name: t.png }));
    await user.selectOptions(within(dialog).getByRole("combobox", { name: t.resolution }), "300");
    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "2-3");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, [1, 2], { kind: "png", dpi: 300 }, expect.any(Function));

    await fake.progress(1, 2);
    expect(within(dialog).getByRole("status")).toHaveTextContent(t.progress(1, 2));
    await user.click(within(dialog).getByRole("button", { name: t.stop }));
    expect(fake.api.cancel).toHaveBeenCalledWith(42);

    await fake.fail({ code: "cancelled", message: "cancelled" });
    await waitFor(() => expect(statusText()).toContain(t.stopped(1)));
  });

  it("exports the pages chosen as a Word document keeping layout by default, and offers text-only (#877)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    expect(within(dialog).queryByText(t.docxNote)).toBeNull();
    expect(within(dialog).queryByRole("radio", { name: t.docxKeepLayout })).toBeNull();

    await user.click(within(dialog).getByRole("radio", { name: t.docx }));
    // What it keeps and what it does not is said before anything is written; the resolution is for
    // images only. Keep-layout is selected by default.
    expect(within(dialog).getByText(t.docxNote)).toBeInTheDocument();
    const keepLayoutRadio = within(dialog).getByRole("radio", { name: t.docxKeepLayout });
    const textOnlyRadio = within(dialog).getByRole("radio", { name: t.docxTextOnly });
    expect(keepLayoutRadio).toBeChecked();
    expect(keepLayoutRadio).toHaveAccessibleDescription(t.docxKeepLayoutNote);
    expect(textOnlyRadio).not.toBeChecked();
    expect(textOnlyRadio).toHaveAccessibleDescription(t.docxTextOnlyNote);
    expect(within(dialog).getByRole("combobox", { name: t.resolution })).toBeDisabled();

    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "3, 1");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      [0, 2],
      { kind: "docx", keepLayout: true },
      expect.any(Function),
    );

    await fake.progress(2, 2);
    await fake.finish(DONE);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(statusText()).toContain(t.done(2));
  });

  it("can switch Word export to text-only and resets to keep-layout when reopened (#877)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    await user.click(within(dialog).getByRole("radio", { name: t.docx }));
    await user.click(within(dialog).getByRole("radio", { name: t.docxTextOnly }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      demoDocument.pages.map((_, index) => index),
      { kind: "docx", keepLayout: false },
      expect.any(Function),
    );
    await fake.finish(DONE);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

    const reopened = await openExport(user);
    await user.click(within(reopened).getByRole("radio", { name: t.docx }));
    expect(within(reopened).getByRole("radio", { name: t.docxKeepLayout })).toBeChecked();
  });

  it("stopped, a Word document has no pages written: it is made whole or not at all (B3-02)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    await user.click(within(dialog).getByRole("radio", { name: t.docx }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await fake.progress(0, demoDocument.pages.length);
    await user.click(within(dialog).getByRole("button", { name: t.stop }));
    await fake.fail({ code: "cancelled", message: "cancelled" });
    await waitFor(() => expect(statusText()).toContain(t.stopped(0)));
  });

  it("exports the pages chosen as Markdown, and says what it keeps (#855)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    expect(within(dialog).queryByText(t.markdownNote)).toBeNull();

    await user.click(within(dialog).getByRole("radio", { name: t.markdown }));
    expect(within(dialog).getByText(t.markdownNote)).toBeInTheDocument();
    expect(within(dialog).getByRole("combobox", { name: t.resolution })).toBeDisabled();
    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "2-3");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      [1, 2],
      { kind: "markdown", recognise: true },
      expect.any(Function),
    );

    await fake.progress(2, 2);
    await fake.finish(DONE);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(statusText()).toContain(t.done(2));
  });

  it("recognises scanned pages for Markdown only, unless told not to, and says how many had no text (#855)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    expect(within(dialog).queryByRole("checkbox", { name: t.recogniseScans })).toBeNull();

    await user.click(within(dialog).getByRole("radio", { name: t.markdown }));
    const recognise = within(dialog).getByRole("checkbox", { name: t.recogniseScans });
    expect(recognise).toBeChecked();
    expect(recognise).toHaveAccessibleDescription(t.recogniseScansNote);
    await user.click(recognise);
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      demoDocument.pages.map((_, index) => index),
      { kind: "markdown", recognise: false },
      expect.any(Function),
    );

    await fake.finish({ ...DONE, scansNotRecognised: 2 });
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(statusText()).toContain(t.doneWithScans(demoDocument.pages.length, 2));
  });

  it("leaves the box unchecked when every page was looked at and none is a scan (#855)", async () => {
    const fake = fakeExportApi();
    const finished = vi.fn();
    const progress = (scans: number): OcrProgress => ({
      doc: 5,
      run: "done",
      pages: 3,
      checked: 3,
      scans,
      recognised: scans,
      failed: 0,
    });
    const { rerender } = render(
      <ExportDialog
        open
        onOpenChange={vi.fn()}
        doc={5}
        pageCount={3}
        currentPage={0}
        encrypted={false}
        api={fake.api}
        onFinished={finished}
        ocrProgress={progress(0)}
      />,
    );
    const user = userEvent.setup();
    await user.click(screen.getByRole("radio", { name: t.markdown }));
    expect(screen.getByRole("checkbox", { name: t.recogniseScans })).not.toBeChecked();

    // Opened again once scans are known, it is checked again.
    const props = {
      onOpenChange: vi.fn(),
      doc: 5,
      pageCount: 3,
      currentPage: 0,
      encrypted: false,
      api: fake.api,
      onFinished: finished,
    };
    rerender(<ExportDialog open={false} {...props} ocrProgress={progress(1)} />);
    rerender(<ExportDialog open {...props} ocrProgress={progress(1)} />);
    await user.click(screen.getByRole("radio", { name: t.markdown }));
    expect(screen.getByRole("checkbox", { name: t.recogniseScans })).toBeChecked();
  });

  it("stopped, a Markdown file has no pages written even after some were read (#855)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    await user.click(within(dialog).getByRole("radio", { name: t.markdown }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    // Pages read are not pages written: the file is made whole at the end, or not at all.
    await fake.progress(1, demoDocument.pages.length);
    await user.click(within(dialog).getByRole("button", { name: t.stop }));
    await fake.fail({ code: "cancelled", message: "cancelled" });
    await waitFor(() => expect(statusText()).toContain(t.stopped(0)));
  });

  it("exports pages as JPG at the resolution the images share (#111)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    const resolution = within(dialog).getByRole("combobox", { name: t.resolution });
    // The resolution is for images only.
    expect(resolution).toBeDisabled();

    await user.click(within(dialog).getByRole("radio", { name: t.jpg }));
    expect(resolution).toBeEnabled();
    await user.selectOptions(resolution, "72");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    const pages = demoDocument.pages.map((_, index) => index);
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, pages, { kind: "jpg", dpi: 72 }, expect.any(Function));
  });

  it("saves the pages chosen as one PDF file (B2-06)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    await user.click(within(dialog).getByRole("radio", { name: t.pdf }));
    // Not images: no resolution.
    expect(within(dialog).getByRole("combobox", { name: t.resolution })).toBeDisabled();
    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "2-4, 7");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, [1, 2, 3, 6], { kind: "pdf" }, expect.any(Function));

    await fake.finish(DONE);
    await waitFor(() => expect(statusText()).toContain(t.done(4)));
  });

  it("splits the document into files of so many pages, and says how many files (B2-06)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    const perFile = within(dialog).getByRole("textbox", { name: t.perFile });
    await user.clear(perFile);
    await user.type(perFile, "5");
    // Typing in the box chooses what it is for.
    expect(within(dialog).getByRole("radio", { name: t.pdfEvery })).toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    const pages = demoDocument.pages.map((_, index) => index);
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, pages, { kind: "pdfEvery", count: 5 }, expect.any(Function));

    await fake.finish(DONE);
    // Twelve pages, five to a file: three files.
    await waitFor(() => expect(statusText()).toContain(t.splitDone(3, pages.length)));
  });

  it("asks for a number of pages for each file, and not for more files than it makes", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, undefined, {
      pages: Array.from({ length: 3000 }, () => ({ widthPt: 612, heightPt: 792 })),
    });
    const dialog = await openExport(user);
    const perFile = within(dialog).getByRole("textbox", { name: t.perFile });
    const start = () => user.click(within(dialog).getByRole("button", { name: t.start }));

    await user.click(within(dialog).getByRole("radio", { name: t.pdfEvery }));
    for (const wrong of ["", "0", "abc", "2.5", "-3"]) {
      await user.clear(perFile);
      if (wrong) await user.type(perFile, wrong);
      await start();
      expect(within(dialog).getByRole("alert")).toHaveTextContent(t.perFileInvalid);
    }
    // 3000 pages a file each: more files than one split makes.
    await user.clear(perFile);
    await user.type(perFile, "1");
    await start();
    expect(within(dialog).getByRole("alert")).toHaveTextContent(t.tooManyFiles(1000));
    expect(fake.api.exportPages).not.toHaveBeenCalled();
    // Three to a file is exactly a thousand files, and all of its 3000 pages (a PDF takes more
    // pages than text or images do).
    await user.clear(perFile);
    await user.type(perFile, "3");
    await start();
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      expect.arrayContaining([0, 2999]),
      { kind: "pdfEvery", count: 3 },
      expect.any(Function),
    );
  });

  const bookmark = (depth: number, pageIndex: number | null): OutlineItem => ({
    id: 0,
    title: "Chapter",
    depth,
    target: pageIndex === null ? null : { kind: "page", pageIndex, x: null, y: null },
  });

  it("splits the whole document by its bookmarks, whatever pages were chosen (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, undefined, {
      outline: { status: "ready", items: [bookmark(0, 2)], truncated: false },
    });
    const dialog = await openExport(user);
    const pages = within(dialog).getByRole("textbox", { name: strings.print.pages });
    await user.type(pages, "2-3");
    await user.click(within(dialog).getByRole("radio", { name: t.pdfByBookmark }));

    expect(within(dialog).getByRole("radio", { name: t.pdfByBookmark })).toHaveAccessibleDescription(t.pdfByBookmarkNote);
    expect(within(dialog).getByText(t.wholeDocument)).toBeInTheDocument();
    expect(pages).toBeDisabled();
    expect(within(dialog).getByRole("radio", { name: strings.print.all(demoDocument.pages.length) })).toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, [], { kind: "pdfByBookmark" }, expect.any(Function));

    // How many files is what the main process says, not what the page would guess.
    await fake.finish({ ...DONE, splitFiles: 2 });
    await waitFor(() => expect(statusText()).toContain(t.splitDone(2, demoDocument.pages.length)));
  });

  it.each([
    ["has none", { status: "none" }, t.noBookmarks],
    ["could not be read", { status: "failed" }, t.bookmarksFailed],
    ["is still being read", { status: "loading" }, t.bookmarksLoading],
    [
      "has no top-level one that goes to a page",
      { status: "ready", items: [bookmark(0, null), bookmark(1, 3)], truncated: false },
      t.noBookmarks,
    ],
    ["has too many", { status: "ready", items: [bookmark(0, 0)], truncated: true }, t.tooManyBookmarks],
  ] satisfies [string, OutlineView, string][])(
    "does not offer to split by bookmarks when the document %s, and says why (B11-01)",
    async (_name, outline, why) => {
      const { user } = renderShell(fakeExportApi().api, undefined, { outline });
      const dialog = await openExport(user);
      const radio = within(dialog).getByRole("radio", { name: t.pdfByBookmark });
      expect(radio).toBeDisabled();
      expect(radio).toHaveAccessibleDescription(why);
      // By size needs no bookmarks.
      expect(within(dialog).getByRole("radio", { name: t.pdfBySize })).toBeEnabled();
    },
  );

  it("explains that the bookmarks would make too many files (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, undefined, {
      outline: { status: "ready", items: [bookmark(0, 0)], truncated: false },
    });
    const dialog = await openExport(user);
    await user.click(within(dialog).getByRole("radio", { name: t.pdfByBookmark }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await fake.fail({ code: "tooManyFiles", message: "" });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.tooManyChapters(1000));
  });

  it("keeps the format chosen when it is opened again and when Tab goes through it (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, undefined, {
      outline: { status: "ready", items: [bookmark(0, 0)], truncated: false },
    });
    for (const name of [t.pdfByBookmark, t.pdfBySize, t.text]) {
      let dialog = await openExport(user);
      await user.click(within(dialog).getByRole("radio", { name }));
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

      dialog = await openExport(user);
      const boxes = [t.perFile, t.maxSize].map((label) => within(dialog).getByRole("textbox", { name: label }));
      for (const box of boxes) act(() => box.focus());
      expect(within(dialog).getByRole("radio", { name })).toBeChecked();
      // A click in a box chooses what it is for.
      if (name === t.text) {
        const start = within(dialog).getByRole("button", { name: t.start });
        act(() => within(dialog).getByRole("radio", { name }).focus());
        for (let stops = 0; document.activeElement !== start; stops++) {
          expect(stops).toBeLessThan(12);
          await user.tab();
        }
        expect(within(dialog).getByRole("radio", { name })).toBeChecked();
        expect(within(dialog).getByRole("radio", { name: strings.print.all(demoDocument.pages.length) })).toBeChecked();
        await user.click(boxes[1]!);
        expect(within(dialog).getByRole("radio", { name: t.pdfBySize })).toBeChecked();
      }
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    }
  });

  it("does not keep a choice that the document no longer allows (B11-01)", async () => {
    const fake = fakeExportApi();
    const props = {
      open: true,
      onOpenChange: vi.fn(),
      doc: 5,
      pageCount: 3,
      currentPage: 1,
      api: fake.api,
      onFinished: vi.fn(),
    };
    const ready: OutlineView = { status: "ready", items: [bookmark(0, 0)], truncated: false };
    const user = userEvent.setup();
    const { rerender } = render(<ExportDialog {...props} outline={ready} />);
    await user.click(screen.getByRole("radio", { name: t.pdfByBookmark }));

    // The bookmarks go while the dialog is open: it says so and sends nothing.
    rerender(<ExportDialog {...props} outline={{ status: "none" }} />);
    await user.click(screen.getByRole("button", { name: t.start }));
    expect(screen.getByRole("alert")).toHaveTextContent(t.noBookmarks);
    expect(fake.api.exportPages).not.toHaveBeenCalled();

    // Opened again, it starts with a choice that can be made.
    rerender(<ExportDialog {...props} open={false} outline={{ status: "none" }} />);
    rerender(<ExportDialog {...props} outline={{ status: "none" }} />);
    expect(await screen.findByRole("radio", { name: t.text })).toBeChecked();

    await user.click(screen.getByRole("radio", { name: t.pdfBySize }));
    rerender(<ExportDialog {...props} open={false} encrypted />);
    rerender(<ExportDialog {...props} encrypted />);
    expect(await screen.findByRole("radio", { name: t.text })).toBeChecked();
  });

  it("splits by size, and says how many files are larger than asked (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    const size = within(dialog).getByRole("textbox", { name: t.maxSize });
    const start = () => user.click(within(dialog).getByRole("button", { name: t.start }));
    await user.click(within(dialog).getByRole("radio", { name: t.pdfBySize }));
    for (const wrong of ["", "0", "0.05", "513", "-1", "1e2", "ten"]) {
      await user.clear(size);
      if (wrong) await user.type(size, wrong);
      await start();
      expect(within(dialog).getByRole("alert")).toHaveTextContent(t.maxSizeInvalid("0.1", 512));
      expect(size).toHaveAttribute("aria-invalid", "true");
    }
    expect(fake.api.exportPages).not.toHaveBeenCalled();
    await user.clear(size);
    await user.type(size, "2.5");
    await start();
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      [],
      { kind: "pdfBySize", maxBytes: 2.5 * 1024 * 1024 },
      expect.any(Function),
    );
    await fake.finish({ ...DONE, splitFiles: 4, splitFilesOverSize: 1 });
    await waitFor(() => expect(statusText()).toContain(t.splitDoneOverSize(4, demoDocument.pages.length, 1)));
  });

  it("accepts the smallest and the largest size it names (B11-01)", async () => {
    for (const [typed, maxBytes] of [
      ["0.1", 104_857],
      ["512", 512 * 1024 * 1024],
    ] as const) {
      const fake = fakeExportApi();
      const { user } = renderShell(fake.api);
      const dialog = await openExport(user);
      const size = within(dialog).getByRole("textbox", { name: t.maxSize });
      await user.clear(size);
      await user.type(size, typed);
      // Typing in the box chooses what it is for.
      expect(within(dialog).getByRole("radio", { name: t.pdfBySize })).toBeChecked();
      await user.click(within(dialog).getByRole("button", { name: t.start }));
      expect(fake.api.exportPages).toHaveBeenCalledWith(5, [], { kind: "pdfBySize", maxBytes }, expect.any(Function));
      cleanup();
    }
  });

  it("explains that a split by size would make too many files (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    await user.click(within(dialog).getByRole("radio", { name: t.pdfBySize }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await fake.fail({ code: "tooManyFiles", message: "" });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.tooManyParts(1000));
  });

  it("says why files could not be written, and that those already saved stay (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    const start = () => user.click(within(dialog).getByRole("button", { name: t.start }));
    const alert = () => within(dialog).findByRole("alert");
    const reason = strings.error.messages.readOnly;

    await user.click(within(dialog).getByRole("radio", { name: t.pdfBySize }));
    await start();
    await fake.progress(2, 3);
    await fake.fail({ code: "readOnly", message: "" });
    expect(await alert()).toHaveTextContent(t.failedBecause(reason, true));
    // Nothing was written before it failed.
    await start();
    await fake.fail({ code: "readOnly", message: "" });
    expect(await alert()).toHaveTextContent(new RegExp(`^${t.failedBecause(reason, false)}$`));
    // One file is written whole or not at all, however many pages were read for it.
    await user.click(within(dialog).getByRole("radio", { name: t.text }));
    await start();
    await fake.progress(2, 3);
    await fake.fail({ code: "diskFull", message: "" });
    const full = t.failedBecause(strings.error.messages.diskFull, false);
    expect(await alert()).toHaveTextContent(new RegExp(`^${full}$`));
  });

  it("forgets what was wrong with a format when another one is chosen (B11-01)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    const size = within(dialog).getByRole("textbox", { name: t.maxSize });
    await user.clear(size);
    await user.click(within(dialog).getByRole("radio", { name: t.pdfBySize }));
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(size).toHaveAttribute("aria-invalid", "true");
    await user.click(within(dialog).getByRole("radio", { name: t.text }));
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
    expect(size).not.toHaveAttribute("aria-invalid", "true");
  });

  it("takes a number of pages for each file that is larger than any document", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);
    const perFile = within(dialog).getByRole("textbox", { name: t.perFile });
    await user.clear(perFile);
    await user.type(perFile, "99999999999");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages.mock.calls[0]?.[2]).toEqual({ kind: "pdfEvery", count: LIMITS.maxPageCount });
  });

  it("does not offer PDF files for an encrypted document, and says why (B2-06)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, undefined, { encrypted: true });
    const dialog = await openExport(user);
    expect(within(dialog).getByRole("radio", { name: t.pdf })).toBeDisabled();
    expect(within(dialog).getByRole("radio", { name: t.pdfEvery })).toBeDisabled();
    expect(within(dialog).getByRole("radio", { name: t.pdfByBookmark })).toBeDisabled();
    expect(within(dialog).getByRole("radio", { name: t.pdfBySize })).toBeDisabled();
    expect(within(dialog).getByText(t.encryptedNote)).toBeInTheDocument();
    // The other formats are as they were.
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(
      5,
      expect.any(Array),
      { kind: "text" },
      expect.any(Function),
    );
  });

  it("opens with the pages chosen in the thumbnails, as a PDF file (B2-06)", async () => {
    const fake = fakeExportApi();
    const editingApi = {
      applyEdit: vi.fn<EditingApi["applyEdit"]>(() => Promise.resolve()),
      undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
      redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
      recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
      discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
    } satisfies EditingApi;
    const state: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };
    render(
      <ReaderShell state={state} onOpen={vi.fn()} loadingDelayMs={0} exportApi={fake.api} editingApi={editingApi} />,
    );
    const user = userEvent.setup();
    await user.click(screen.getByRole("tab", { name: strings.sidebar.thumbnailsTab }));
    const thumb = (number: number) => screen.getByRole("option", { name: strings.canvas.page(number) });
    await user.click(thumb(2));
    await user.keyboard("{Shift>}");
    await user.click(thumb(4));
    await user.keyboard("{/Shift}{Control>}");
    await user.click(thumb(6));
    await user.keyboard("{/Control}");
    fireEvent.contextMenu(thumb(6));
    await user.click(await screen.findByRole("menuitem", { name: new RegExp(`^${strings.pages.saveSelected}`) }));

    const dialog = await screen.findByRole("dialog", { name: t.title });
    expect(within(dialog).getByRole("radio", { name: t.pdf })).toBeChecked();
    expect(within(dialog).getByRole("textbox", { name: strings.print.pages })).toHaveValue("2-4, 6");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(fake.api.exportPages).toHaveBeenCalledWith(5, [1, 2, 3, 5], { kind: "pdf" }, expect.any(Function));
    await fake.finish(null);

    // Opened from the menu, it starts over: every page.
    await user.keyboard("{Escape}");
    const again = await openExport(user);
    expect(within(again).getByRole("textbox", { name: strings.print.pages })).toHaveValue("");
    expect(within(again).getByRole("radio", { name: strings.print.all(demoDocument.pages.length) })).toBeChecked();
  });

  it("stays open when the user closes the system's dialog, and explains failures", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await fake.finish(null);
    expect(screen.getByRole("dialog", { name: t.title })).toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: t.start }));
    await fake.fail({ code: "unreadable", message: "" });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.failed);
  });

  it("explains a page range that is not in the document", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api);
    const dialog = await openExport(user);

    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "99");
    await user.click(within(dialog).getByRole("button", { name: t.start }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.print.invalid(demoDocument.pages.length));
    expect(fake.api.exportPages).not.toHaveBeenCalled();
  });

  it("is not offered when the author forbids copying (MVP-19)", async () => {
    const fake = fakeExportApi();
    const { user } = renderShell(fake.api, { copy: false, print: true, printHighQuality: true, modify: true, assemble: true, annotate: true, fillForms: true });
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const item = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.export}`) });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
  });
});
