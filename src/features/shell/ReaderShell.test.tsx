import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";

import { demoDocument } from "@/features/shell/demo";
import type { ExportApi } from "@/features/export/api";
import type { SensitiveApi } from "@/features/sensitive/api";
import type { DocumentPermissions, ShellDocument, ShellState } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import { APP_VERSION } from "@/features/shell/version";
import type { SearchApi } from "@/features/search/useSearch";
import { strings } from "@/i18n";
import type { LinksApi } from "@/features/links/source";
import type { RecentApi } from "@/features/recent/api";
import { PRINT_SCALE, printScale } from "@/features/print/render";
import type { TextApi } from "@/features/text/source";
import type { PageRenderer } from "@/features/viewer/renderer";
import { contentWidth, layoutPages, pageLeft } from "@/features/viewer/layout";
import type { OutlineView } from "@/features/outline/tree";
import type { EditingApi } from "@/features/thumbnails/api";
import type { AnnotationsApi } from "@/features/annotations/source";
import type { LinkPreview, PageLink, PageText, PersonalDataMatches, RecentFile, SearchEvent } from "@/ipc/generated/contract";
import { mediaQuery } from "@/test/setup";

const openState: ShellState = { kind: "open", document: demoDocument };

function renderShell(state: ShellState, props: Partial<Parameters<typeof ReaderShell>[0]> = {}) {
  const onOpen = vi.fn();
  const utils = render(<ReaderShell state={state} onOpen={onOpen} loadingDelayMs={0} {...props} />);
  return { onOpen, user: userEvent.setup(), ...utils };
}

const statusText = () => screen.getByRole("contentinfo").textContent ?? "";

/** The main process's side of sensitive documents (B3-05): every file can be marked. */
function fakeSensitiveApi() {
  return {
    check: vi.fn((): Promise<"ready"> => Promise.resolve("ready")),
    set: vi.fn((): Promise<void> => Promise.resolve()),
    list: vi.fn(() => Promise.resolve([])),
    remove: vi.fn(() => Promise.resolve([])),
    copy: vi.fn((): Promise<void> => Promise.resolve()),
  } satisfies SensitiveApi;
}

describe("states", () => {
  it("empty: offers to open a file and states the privacy promise", async () => {
    const { onOpen, user } = renderShell({ kind: "empty" });

    expect(screen.getByRole("heading", { name: strings.empty.title })).toBeInTheDocument();
    expect(screen.getByText(strings.empty.privacyNote)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.empty.openButton }));
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("empty: renders the privacy illustration with aria-hidden and viewBox", () => {
    const { container } = renderShell({ kind: "empty" });

    const canvas = container.querySelector("[data-region='canvas']");
    const svg = canvas?.querySelector("svg[aria-hidden='true']");
    expect(svg).toBeInTheDocument();
    expect(svg).toHaveAttribute("viewBox", "0 0 96 96");
    expect(svg).toHaveClass("size-24", "text-muted-foreground");
  });

  it("drop indicator: reflects dropActive state with scale and opacity classes", () => {
    const { container, rerender } = renderShell({ kind: "empty" }, { dropActive: false });

    const indicator = container.querySelector("[data-drop-indicator]");
    expect(indicator).toBeInTheDocument();
    expect(indicator).toHaveClass("transition-[scale,opacity]");
    expect(indicator).toHaveClass("opacity-0", "scale-[0.98]");
    expect(indicator).toHaveClass("border-dashed", "border-primary");

    rerender(<ReaderShell state={{ kind: "empty" }} onOpen={vi.fn()} loadingDelayMs={0} dropActive={true} />);
    expect(indicator).toHaveClass("opacity-100", "scale-100");
  });

  it("loading: shows the file name once the delay has passed", () => {
    vi.useFakeTimers();
    try {
      render(<ReaderShell state={{ kind: "loading", displayName: "報告.pdf" }} onOpen={vi.fn()} />);
      expect(screen.queryByText(strings.loading("報告.pdf"))).not.toBeInTheDocument();
      act(() => vi.advanceTimersByTime(300));
      expect(screen.getByText(strings.loading("報告.pdf"))).toBeInTheDocument();
      expect(screen.getByRole("status").querySelector('[aria-hidden="true"]')).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it("error: explains the error and offers retry only when it can help", () => {
    const onRetry = vi.fn();
    const { rerender } = renderShell({ kind: "error", code: "corrupted", displayName: "報告.pdf" }, { onRetry });

    const alert = screen.getByRole("alert");
    expect(within(alert).getByText(strings.error.messages.corrupted)).toBeInTheDocument();
    expect(within(alert).getByRole("button", { name: strings.error.openAnother })).toBeInTheDocument();
    expect(within(alert).queryByRole("button", { name: strings.error.retry })).not.toBeInTheDocument();

    rerender(
      <ReaderShell state={{ kind: "error", code: "workerCrashed" }} onOpen={vi.fn()} onRetry={onRetry} />,
    );
    expect(screen.getByRole("button", { name: strings.error.retry })).toBeInTheDocument();
  });

  it("password: asks for it, hands it over once and clears the field", async () => {
    const onUnlock = vi.fn();
    const onClose = vi.fn();
    const { user } = renderShell({ kind: "password", displayName: "機密.pdf", wrong: false }, { onUnlock, onClose });

    const form = screen.getByRole("form", { name: strings.password.title });
    expect(within(form).getByText(strings.password.description("機密.pdf"))).toBeInTheDocument();
    const field = screen.getByLabelText(strings.password.label);
    expect(field).toHaveAttribute("type", "password");
    expect(field).toHaveFocus();
    expect(screen.getByRole("button", { name: strings.password.submit })).toBeDisabled();
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();

    await user.type(field, "s3cret{Enter}");
    expect(onUnlock).toHaveBeenCalledExactlyOnceWith("s3cret", false);
    expect(field).toHaveValue("");
    await user.click(screen.getByRole("button", { name: strings.password.cancel }));
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("password: cancelling clears the field at once and hands nothing over (#959)", async () => {
    const onUnlock = vi.fn();
    const onClose = vi.fn();
    const { user } = renderShell({ kind: "password", displayName: "機密.pdf", wrong: false }, { onUnlock, onClose });
    const field = screen.getByLabelText(strings.password.label);
    await user.type(field, "s3cret");
    await user.click(screen.getByRole("button", { name: strings.password.cancel }));
    // Still shown here: the tab is only closed by the main process.
    expect(field).toBeInTheDocument();
    expect(field).toHaveValue("");
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(onUnlock).not.toHaveBeenCalled();
  });

  it("password: says when the last one was wrong", () => {
    renderShell({ kind: "password", displayName: "機密.pdf", wrong: true });
    expect(screen.getByRole("alert")).toHaveTextContent(strings.password.wrong);
    expect(screen.getByLabelText(strings.password.label)).toHaveAttribute("aria-invalid", "true");
  });

  it("password: remembering is offered when the file allows it, off until the user ticks it, and kept across a wrong password (B2-26)", async () => {
    const onUnlock = vi.fn();
    const asking = (wrong: boolean): ShellState => ({
      kind: "password",
      displayName: "機密.pdf",
      wrong,
      canRemember: true,
      rememberedFailed: false,
    });
    const { user, rerender } = renderShell(asking(false), { onUnlock });
    const box = screen.getByRole("checkbox", { name: new RegExp(strings.password.remember) });
    expect(box).not.toBeChecked();
    expect(screen.getByText(strings.password.rememberNote)).toBeInTheDocument();

    // Not ticked: the main process is told not to keep it.
    await user.type(screen.getByLabelText(strings.password.label), "first{Enter}");
    expect(onUnlock).toHaveBeenLastCalledWith("first", false);

    // Ticked, and the password was wrong: the box is still ticked for the next try.
    await user.click(box);
    await user.type(screen.getByLabelText(strings.password.label), "second{Enter}");
    expect(onUnlock).toHaveBeenLastCalledWith("second", true);
    rerender(<ReaderShell state={asking(true)} onOpen={vi.fn()} onUnlock={onUnlock} loadingDelayMs={0} />);
    expect(screen.getByRole("checkbox", { name: new RegExp(strings.password.remember) })).toBeChecked();
    await user.type(screen.getByLabelText(strings.password.label), "third{Enter}");
    expect(onUnlock).toHaveBeenLastCalledWith("third", true);
  });

  it("password: says why it cannot be remembered, and that the remembered one failed (B2-26)", () => {
    const { rerender } = renderShell({
      kind: "password",
      displayName: "機密.pdf",
      wrong: false,
      canRemember: false,
      rememberedFailed: false,
    });
    expect(screen.queryByRole("checkbox")).not.toBeInTheDocument();
    expect(screen.getByText(strings.password.cannotRemember)).toBeInTheDocument();

    rerender(
      <ReaderShell
        state={{ kind: "password", displayName: "機密.pdf", wrong: false, canRemember: true, rememberedFailed: true }}
        onOpen={vi.fn()}
        loadingDelayMs={0}
      />,
    );
    expect(screen.getByRole("status")).toHaveTextContent(strings.password.rememberedFailed);
    // Nothing was typed wrongly, so there is no alert.
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("a file opened with its remembered password says so, and the password can be forgotten (B2-26)", async () => {
    const onForgetPassword = vi.fn();
    const recalled: ShellState = {
      kind: "open",
      document: { ...demoDocument, encrypted: true, passwordRemembered: true, passwordRecalled: true },
    };
    const { user } = renderShell(recalled, { onForgetPassword });
    const banner = screen.getByRole("region", { name: strings.password.recalled.label });
    expect(banner).toHaveTextContent(strings.password.recalled.text);

    await user.click(within(banner).getByRole("button", { name: strings.password.recalled.forget }));
    expect(onForgetPassword).toHaveBeenCalledTimes(1);
    expect(statusText()).toContain(strings.password.forgotten);
    // The notice goes with the password, and the focus does not fall out of the page.
    expect(screen.getByRole("main", { name: strings.canvas.label })).toHaveFocus();

    // Closing the notice keeps the password; the menu can still forget it.
    await user.click(within(banner).getByRole("button", { name: strings.password.recalled.dismiss }));
    expect(screen.queryByRole("region", { name: strings.password.recalled.label })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.password.forgetMenu }));
    expect(onForgetPassword).toHaveBeenCalledTimes(2);
  });

  it("the menu has nothing to forget for a file without a remembered password (B2-26)", async () => {
    const { user } = renderShell(
      { kind: "open", document: { ...demoDocument, encrypted: true, passwordRemembered: false } },
      { onForgetPassword: vi.fn() },
    );
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    expect(await screen.findByRole("menuitem", { name: strings.menu.settings })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: strings.password.forgetMenu })).not.toBeInTheDocument();
  });

  it("a password typed in and remembered can be forgotten from the menu, without a notice (B2-26)", async () => {
    const onForgetPassword = vi.fn();
    const { user } = renderShell(
      { kind: "open", document: { ...demoDocument, encrypted: true, passwordRemembered: true } },
      { onForgetPassword },
    );
    // It was typed in this time, not recalled: no notice.
    expect(screen.queryByRole("region", { name: strings.password.recalled.label })).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.password.forgetMenu }));
    expect(onForgetPassword).toHaveBeenCalledTimes(1);
  });

  it("error: explains encryption the app cannot open", () => {
    renderShell({ kind: "error", code: "unsupportedEncryption", displayName: "憑證.pdf" });
    expect(screen.getByRole("alert")).toHaveTextContent(strings.error.messages.unsupportedEncryption);
  });

  it("open: shows toolbar, outline, pages and status", () => {
    renderShell(openState);

    expect(screen.getByRole("toolbar")).toBeInTheDocument();
    expect(screen.getByRole("complementary", { name: strings.sidebar.label })).toBeInTheDocument();
    // Virtual scrolling: only the pages near the viewport are mounted (MVP-07).
    const mounted = screen.getAllByRole("img", { name: /^第 \d+ 頁$/ });
    expect(mounted.length).toBeGreaterThan(0);
    expect(mounted.length).toBeLessThan(12);
    expect(mounted[0]).toHaveAccessibleName("第 1 頁");
    expect(screen.queryByRole("img", { name: "第 12 頁" })).not.toBeInTheDocument();
    expect(statusText()).toContain("報告.pdf");
    expect(statusText()).toContain("第 1 / 12 頁 · 符合寬度");
  });
});

describe("open document", () => {
  it("shows the blocked-content banner until dismissed", async () => {
    const { user } = renderShell(openState);

    const banner = screen.getByRole("region", { name: strings.banner.label });
    expect(banner).toHaveTextContent("已封鎖此文件中的 3 項內容：JavaScript 腳本、開檔自動動作、遠端資源引用。");
    await user.click(within(banner).getByRole("button", { name: strings.banner.dismiss }));
    expect(screen.queryByRole("region", { name: strings.banner.label })).not.toBeInTheDocument();
  });

  it("says in the status bar while the window is kept out of screen captures, or cannot be (B3-13)", () => {
    const { rerender } = renderShell(openState);
    expect(statusText()).not.toContain(strings.sensitive.captureOn);
    // Any tab's sensitive document keeps the whole window out: this document need not be one.
    rerender(<ReaderShell state={openState} onOpen={() => {}} loadingDelayMs={0} captureProtection="on" />);
    expect(statusText()).toContain(strings.sensitive.captureOn);
    expect(screen.getByText(strings.sensitive.captureOn).closest("[title]")).toHaveAttribute(
      "title",
      strings.sensitive.captureOnNote,
    );
    rerender(<ReaderShell state={openState} onOpen={() => {}} loadingDelayMs={0} captureProtection="failed" />);
    expect(statusText()).not.toContain(strings.sensitive.captureOn);
    expect(statusText()).toContain(strings.sensitive.captureFailed);
  });

  it("has no banner when nothing was blocked", () => {
    renderShell({ kind: "open", document: { ...demoDocument, findings: [] } });
    expect(screen.queryByRole("region", { name: strings.banner.label })).not.toBeInTheDocument();
  });

  it("the details list every blocked kind with its count, and offer no way to run any of it", async () => {
    const { user } = renderShell({
      kind: "open",
      document: {
        ...demoDocument,
        findings: [
          { kind: "uncReference", count: 1 },
          { kind: "javaScript", count: 2 },
          { kind: "openAction", count: 1 },
        ],
      },
    });

    const detailsButton = screen.getByRole("button", { name: strings.banner.details });
    expect(detailsButton).toHaveAttribute("aria-expanded", "false");
    await user.click(detailsButton);
    const panel = screen.getByRole("complementary", { name: strings.banner.detailsTitle });
    expect(detailsButton).toHaveAttribute("aria-expanded", "true");
    expect(within(panel).getByRole("button", { name: strings.banner.detailsClose })).toHaveFocus();
    expect(within(panel).getByText(strings.banner.detailsNote)).toBeInTheDocument();

    const rows = within(panel).getAllByRole("listitem");
    expect(rows.map((row) => row.getAttribute("data-kind"))).toEqual(["javaScript", "openAction", "uncReference"]);
    expect(rows[0]).toHaveTextContent(`${strings.findings.javaScript.name}2 項${strings.findings.javaScript.description}`);
    // The UNC row stands out: following it can send the user's account hash to a server.
    expect(within(rows[2]!).getByText(strings.findings.uncReference.name)).toHaveClass("text-destructive");
    // Closing is the only thing the panel can do.
    expect(within(panel).getAllByRole("button")).toHaveLength(1);
    expect(within(panel).queryByRole("note")).not.toBeInTheDocument();

    await user.keyboard("{Escape}");
    expect(screen.queryByRole("complementary", { name: strings.banner.detailsTitle })).not.toBeInTheDocument();
    expect(detailsButton).toHaveFocus();
  });

  it("an unfinished scan is shown even when nothing was found", async () => {
    const { user } = renderShell({ kind: "open", document: { ...demoDocument, findings: [], scanComplete: false } });

    const banner = screen.getByRole("region", { name: strings.banner.label });
    expect(banner).toHaveTextContent(strings.banner.scanIncomplete);
    await user.click(within(banner).getByRole("button", { name: strings.banner.details }));
    const panel = screen.getByRole("complementary", { name: strings.banner.detailsTitle });
    expect(within(panel).getByRole("note")).toHaveTextContent(strings.banner.scanIncomplete);
    await user.click(within(panel).getByRole("button", { name: strings.banner.detailsClose }));
    expect(screen.queryByRole("complementary", { name: strings.banner.detailsTitle })).not.toBeInTheDocument();
  });

  it("jumps to a page from the outline and from the page field", async () => {
    const { user } = renderShell(openState);

    await user.click(screen.getByRole("treeitem", { name: "第 2 章 方法" }));
    expect(statusText()).toContain("第 5 / 12 頁");

    const pageField = screen.getByRole("textbox", { name: strings.toolbar.pageNumber });
    await user.clear(pageField);
    await user.type(pageField, "99{Enter}");
    expect(screen.getByRole("alert")).toHaveTextContent(strings.toolbar.pageOutOfRange(12));
    expect(statusText()).toContain("第 5 / 12 頁");

    await user.clear(pageField);
    await user.type(pageField, "3{Enter}");
    expect(statusText()).toContain("第 3 / 12 頁");
  });

  it("zooms and rotates from the toolbar", async () => {
    const { user } = renderShell(openState);

    await user.click(screen.getByRole("button", { name: strings.toolbar.zoomIn }));
    expect(statusText()).toContain("110%");
    await user.selectOptions(screen.getByRole("combobox", { name: strings.toolbar.zoomLevel }), "200");
    expect(statusText()).toContain("200%");

    const firstPage = screen.getByRole("img", { name: "第 1 頁" });
    const { width, height } = firstPage.style;
    await user.click(screen.getByRole("button", { name: strings.toolbar.rotateCw }));
    expect(firstPage.style.width).toBe(height);
    expect(firstPage.style.height).toBe(width);
  });

  it("resets the view when another document opens", async () => {
    const { user, rerender } = renderShell(openState);
    await user.click(screen.getByRole("button", { name: strings.toolbar.zoomIn }));
    expect(statusText()).toContain("110%");

    rerender(
      <ReaderShell state={{ kind: "open", document: { ...demoDocument } }} onOpen={vi.fn()} loadingDelayMs={0} />,
    );
    expect(statusText()).toContain("第 1 / 12 頁 · 符合寬度");
  });
});

describe("shortcuts", () => {
  it("Ctrl+O opens a file in any state", async () => {
    const { onOpen, user } = renderShell({ kind: "empty" });
    await user.keyboard("{Control>}o{/Control}");
    expect(onOpen).toHaveBeenCalledTimes(1);
  });

  it("zoom shortcuts change the zoom", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{Control>}={/Control}");
    expect(statusText()).toContain("110%");
    await user.keyboard("{Control>}-{/Control}{Control>}-{/Control}");
    expect(statusText()).toContain("90%");
    await user.keyboard("{Control>}0{/Control}");
    expect(statusText()).toContain(strings.toolbar.fitPage);
    await user.keyboard("{Control>}1{/Control}");
    expect(statusText()).toContain("100%");
  });

  it("Ctrl+F opens the search bar with focus; Escape closes it", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{Control>}f{/Control}");
    const field = screen.getByRole("textbox", { name: strings.search.placeholder });
    expect(field).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("search")).not.toBeInTheDocument();
    expect(screen.getByRole("main")).toHaveFocus();
  });

  it("places the search bar inside the canvas container below banners (#281)", async () => {
    const { user } = renderShell({
      kind: "open",
      document: {
        ...demoDocument,
        findings: [{ kind: "javaScript", count: 1 }],
      },
    });

    const banner = screen.getByRole("region", { name: strings.banner.label });
    expect(banner).toBeInTheDocument();

    await user.keyboard("{Control>}f{/Control}");
    const searchBar = screen.getByRole("search");
    const main = screen.getByRole("main");

    // The search bar and <main> share a canvas container positioned as a sibling below banners
    expect(searchBar.parentElement?.parentElement).toBe(main.parentElement);
    expect(banner.parentElement).not.toBe(main.parentElement);
  });

  it("Enter searches, hits are marked on the pages, F3 steps through them, closing clears the marks", async () => {
    let emit: (event: SearchEvent) => void = () => {};
    const searchApi = {
      search: vi.fn((_args, onEvent: (event: SearchEvent) => void) => {
        emit = (event) => act(() => onEvent(event));
        return new Promise<void>(() => {});
      }),
      cancel: vi.fn(() => Promise.resolve()),
    } satisfies SearchApi;
    const { user } = renderShell({ kind: "open", document: { ...demoDocument, doc: 5 } }, { searchApi });
    const line = { ul: { x: 72, y: 72 }, ur: { x: 144, y: 72 }, ll: { x: 72, y: 84 }, lr: { x: 144, y: 84 } };
    const marks = (selector = "polygon") => document.querySelectorAll(`[data-highlights] ${selector}`);

    await user.keyboard("{Control>}f{/Control}needle{Enter}");
    expect(searchApi.search).toHaveBeenCalledWith(
      expect.objectContaining({ doc: 5, query: "needle", caseSensitive: false }),
      expect.any(Function),
    );
    emit({ kind: "hits", pageIndex: 0, hits: [{ quads: [line] }, { quads: [line] }] });
    emit({ kind: "done", totalHits: 2, truncated: false, noTextLayer: false });
    const search = screen.getByRole("search");
    expect(within(search).getByRole("status")).toHaveTextContent(strings.search.count(1, 2));
    expect(marks()).toHaveLength(3); // two hits, one of them outlined
    expect(marks("[data-current]")).toHaveLength(1);

    // F3 works from the search field too.
    await user.keyboard("{F3}");
    expect(within(search).getByRole("status")).toHaveTextContent(strings.search.count(2, 2));
    await user.keyboard("{Shift>}{F3}{/Shift}");
    expect(within(search).getByRole("status")).toHaveTextContent(strings.search.count(1, 2));

    await user.keyboard("{Escape}");
    expect(marks()).toHaveLength(0);
    // F3 reopens the bar and searches again.
    await user.keyboard("{F3}");
    expect(screen.getByRole("search")).toBeInTheDocument();
    expect(searchApi.search).toHaveBeenCalledTimes(2);
  });

  describe("links", () => {
    const pageLinks: PageLink[] = [
      {
        id: { pageIndex: 0, index: 0 },
        rect: { x0: 72, y0: 80, x1: 300, y1: 102 },
        target: { kind: "page", pageIndex: 7, x: null, y: null },
      },
      {
        id: { pageIndex: 0, index: 1 },
        rect: { x0: 72, y0: 120, x1: 300, y1: 142 },
        target: { kind: "uri", uri: "https://example.invalid/docs" },
      },
      {
        id: { pageIndex: 0, index: 2 },
        rect: { x0: 72, y0: 160, x1: 300, y1: 182 },
        target: { kind: "blocked", action: "launch", target: "calc.exe" },
      },
    ];
    const preview: LinkPreview = {
      uri: "https://example.invalid/docs",
      opens: "https://example.invalid/docs",
      host: "example.invalid",
      asciiHost: null,
    };
    const beacon: LinkPreview = {
      uri: "https://img.example.invalid/beacon.png",
      opens: "https://img.example.invalid/beacon.png",
      host: "img.example.invalid",
      asciiHost: null,
    };
    const setup = () => {
      const linksApi = {
        getPageLinks: vi.fn((_doc: number, pageIndex: number) => Promise.resolve(pageIndex === 0 ? pageLinks : [])),
        describeLink: vi.fn(() => Promise.resolve(preview)),
        openLink: vi.fn(() => Promise.resolve()),
        describeOutlineLink: vi.fn(() => Promise.resolve(preview)),
        openOutlineLink: vi.fn(() => Promise.resolve()),
        describeRemoteAddress: vi.fn(() => Promise.resolve(beacon)),
        openRemoteAddress: vi.fn(() => Promise.resolve()),
      } satisfies LinksApi;
      const outline: OutlineView = {
        status: "ready",
        truncated: false,
        items: [
          { id: 1, title: "第 1 章", depth: 0, target: { kind: "page", pageIndex: 0, x: null, y: null } },
          { id: 2, title: "官方網站", depth: 0, target: { kind: "uri", uri: "https://example.invalid/docs" } },
          { id: 3, title: "執行程式", depth: 0, target: { kind: "blocked", action: "launch", target: "calc.exe" } },
        ],
      };
      const utils = renderShell({ kind: "open", document: { ...demoDocument, doc: 5 } }, { linksApi, outline });
      return { ...utils, linksApi };
    };

    it("an internal link jumps to its page; the status bar says what a link does", async () => {
      const { user, linksApi } = setup();

      const toPage = await screen.findByRole("button", { name: "前往第 8 頁" });
      await user.hover(toPage);
      expect(statusText()).toContain("前往第 8 頁");
      await user.click(toPage);
      expect(statusText()).toContain("第 8 / 12 頁");
      expect(linksApi.getPageLinks).toHaveBeenCalledWith(5, 0);
    });

    it("a web link opens only after confirmation, named by its id", async () => {
      const { user, linksApi } = setup();

      await user.click(await screen.findByRole("button", { name: "https://example.invalid/docs" }));
      const dialog = await screen.findByRole("dialog", { name: strings.links.confirmTitle });
      expect(linksApi.describeLink).toHaveBeenCalledWith(5, { pageIndex: 0, index: 1 });
      expect(within(dialog).getByText("example.invalid")).toHaveAttribute("data-host");
      expect(within(dialog).getByLabelText(strings.links.confirmFullUrl)).toHaveTextContent("https://example.invalid/docs");
      // Cancel is where the focus starts; Escape cancels.
      await waitFor(() => expect(within(dialog).getByRole("button", { name: strings.links.cancel })).toHaveFocus());
      await user.keyboard("{Escape}");
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      expect(linksApi.openLink).not.toHaveBeenCalled();

      await user.click(screen.getByRole("button", { name: "https://example.invalid/docs" }));
      await user.click(await screen.findByRole("button", { name: strings.links.open }));
      expect(linksApi.openLink).toHaveBeenCalledWith(5, { pageIndex: 0, index: 1 });
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("says so when the system cannot open it, and stays open", async () => {
      const { user, linksApi } = setup();
      linksApi.openLink.mockRejectedValueOnce({ code: "internal", message: "" });

      await user.click(await screen.findByRole("button", { name: "https://example.invalid/docs" }));
      await user.click(await screen.findByRole("button", { name: strings.links.open }));
      expect(await screen.findByRole("alert")).toHaveTextContent(strings.links.openFailed);
      expect(screen.getByRole("dialog", { name: strings.links.confirmTitle })).toBeInTheDocument();
    });

    it("an outline item with a web link is confirmed and opened by its position (#49)", async () => {
      const { user, linksApi } = setup();

      await user.click(screen.getByRole("treeitem", { name: /官方網站/ }));
      const dialog = await screen.findByRole("dialog", { name: strings.links.confirmTitle });
      expect(linksApi.describeOutlineLink).toHaveBeenCalledWith(5, 1);
      await user.click(within(dialog).getByRole("button", { name: strings.links.open }));
      expect(linksApi.openOutlineLink).toHaveBeenCalledWith(5, 1);
      expect(linksApi.openLink).not.toHaveBeenCalled();
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

      // A blocked outline item explains itself, like a blocked link on a page.
      await user.click(screen.getByRole("treeitem", { name: /執行程式/ }));
      const blocked = await screen.findByRole("dialog", { name: strings.links.blockedTitle });
      expect(blocked).toHaveTextContent(strings.links.blocked.launch.description);
      expect(linksApi.describeOutlineLink).toHaveBeenCalledTimes(1);
    });

    it("a remote reference's web address opens in the browser only after confirmation, by its position (B3-08)", async () => {
      const { user, linksApi } = setup();

      await user.click(screen.getByRole("button", { name: strings.banner.details }));
      const panel = screen.getByRole("complementary", { name: strings.banner.detailsTitle });
      const addresses = within(panel).getByRole("region", { name: strings.banner.addressesTitle });
      expect(addresses).toHaveTextContent("https://img.example.invalid/beacon.png");
      const open = within(addresses).getByRole("button", { name: strings.banner.openAddress });
      expect(open).toHaveAccessibleDescription("https://img.example.invalid/beacon.png");
      await user.click(open);
      const dialog = await screen.findByRole("dialog", { name: strings.links.confirmTitle });
      expect(linksApi.describeRemoteAddress).toHaveBeenCalledWith(5, 0);
      expect(within(dialog).getByLabelText(strings.links.confirmFullUrl)).toHaveTextContent(
        "https://img.example.invalid/beacon.png",
      );
      // Nothing is opened until the user says so.
      expect(linksApi.openRemoteAddress).not.toHaveBeenCalled();
      await user.click(within(dialog).getByRole("button", { name: strings.links.open }));
      expect(linksApi.openRemoteAddress).toHaveBeenCalledWith(5, 0);
      expect(linksApi.openLink).not.toHaveBeenCalled();
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    });

    it("a blocked link only explains why, with nothing to open it", async () => {
      const { user, linksApi } = setup();

      await user.click(await screen.findByRole("button", { name: "已封鎖：啟動外部程式" }));
      const dialog = await screen.findByRole("dialog", { name: strings.links.blockedTitle });
      expect(dialog).toHaveTextContent(strings.links.blocked.launch.description);
      expect(within(dialog).getByLabelText(strings.links.blockedContent)).toHaveTextContent("calc.exe");
      expect(within(dialog).getAllByRole("button").map((button) => button.textContent)).toEqual([
        strings.links.blockedCopy,
        strings.links.close,
      ]);
      await waitFor(() => expect(within(dialog).getByRole("button", { name: strings.links.close })).toHaveFocus());
      await user.click(within(dialog).getByRole("button", { name: strings.links.close }));
      await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      expect(linksApi.describeLink).not.toHaveBeenCalled();
      expect(linksApi.openLink).not.toHaveBeenCalled();
    });

    describe("editing links", () => {
      const deferred = <T,>() => {
        let resolve!: (value: T | PromiseLike<T>) => void;
        let reject!: (reason?: unknown) => void;
        const promise = new Promise<T>((res, rej) => {
          resolve = res;
          reject = rej;
        });
        return { promise, resolve, reject };
      };

      const setupEdit = (applyEdit = vi.fn().mockResolvedValue(undefined)) => {
        const linksApi = {
          getPageLinks: vi.fn((_doc: number, pageIndex: number) => Promise.resolve(pageIndex === 0 ? pageLinks : [])),
          describeLink: vi.fn(() => Promise.resolve(preview)),
          openLink: vi.fn(() => Promise.resolve()),
          describeOutlineLink: vi.fn(() => Promise.resolve(preview)),
          openOutlineLink: vi.fn(() => Promise.resolve()),
          describeRemoteAddress: vi.fn(() => Promise.resolve(beacon)),
          openRemoteAddress: vi.fn(() => Promise.resolve()),
        } satisfies LinksApi;
        const editingApi: EditingApi = {
          applyEdit,
          undo: vi.fn().mockResolvedValue(undefined),
          redo: vi.fn().mockResolvedValue(undefined),
          recover: vi.fn().mockResolvedValue(undefined),
          discardRecovered: vi.fn().mockResolvedValue(undefined),
        };
        const utils = renderShell(
          { kind: "open", document: { ...demoDocument, doc: 5, session: 1 } },
          { linksApi, editingApi },
        );
        return { ...utils, applyEdit, linksApi };
      };

      const openAddDialog = async (user: ReturnType<typeof userEvent.setup>) => {
        const linkTool = screen.getByRole("button", { name: strings.links.tool });
        await user.click(linkTool);
        await user.keyboard("{Enter}");
        return screen.findByRole("dialog", { name: strings.links.addTitle });
      };

      const openEditDialog = async (user: ReturnType<typeof userEvent.setup>) => {
        const linkTool = screen.getByRole("button", { name: strings.links.tool });
        await user.click(linkTool);
        const uriLink = await screen.findByRole("button", { name: "https://example.invalid/docs" });
        await user.click(uriLink);
        await user.keyboard("{Enter}");
        return screen.findByRole("dialog", { name: strings.links.editTitle });
      };

      it("rejects the default https:// without calling applyEdit and keeps the dialog open", async () => {
        const { user, applyEdit } = setupEdit();
        const dialog = await openAddDialog(user);

        await user.click(within(dialog).getByRole("tab", { name: strings.links.targetUri }));
        await user.click(within(dialog).getByRole("button", { name: strings.links.add }));

        expect(screen.getByRole("dialog", { name: strings.links.addTitle })).toBeInTheDocument();
        expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.links.uriEmptyHost);
        expect(applyEdit).not.toHaveBeenCalled();
      });

      it("keeps input and tab on applyEdit rejection in add mode, then closes when retry succeeds", async () => {
        const applyEdit = vi
          .fn()
          .mockRejectedValueOnce(new Error("boom"))
          .mockResolvedValueOnce(undefined)
          .mockRejectedValueOnce(new Error("boom"))
          .mockResolvedValueOnce(undefined);
        const { user } = setupEdit(applyEdit);

        // Add mode (page): preserves page input and tab on rejection, closes on retry success.
        const pageDialog = await openAddDialog(user);
        const pageInput = within(pageDialog).getByLabelText(strings.links.pageNumber);
        fireEvent.change(pageInput, { target: { value: "4" } });
        await user.click(within(pageDialog).getByRole("button", { name: strings.links.add }));

        expect(await within(pageDialog).findByRole("alert")).toHaveTextContent(strings.links.addFailed);
        expect(within(pageDialog).getByRole("tab", { name: strings.links.targetPage })).toHaveAttribute("aria-selected", "true");
        expect(within(pageDialog).getByLabelText(strings.links.pageNumber)).toHaveValue(4);

        await user.click(within(pageDialog).getByRole("button", { name: strings.links.add }));
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

        // Add mode (URI): preserves input and tab on rejection, closes on retry success.
        const addDialog = await openAddDialog(user);
        await user.click(within(addDialog).getByRole("tab", { name: strings.links.targetUri }));
        const addUriInput = within(addDialog).getByLabelText(strings.links.uriLabel);
        fireEvent.change(addUriInput, { target: { value: "https://example.org/keep-me" } });
        await user.click(within(addDialog).getByRole("button", { name: strings.links.add }));

        expect(await within(addDialog).findByRole("alert")).toHaveTextContent(strings.links.addFailed);
        expect(within(addDialog).getByRole("tab", { name: strings.links.targetUri })).toHaveAttribute("aria-selected", "true");
        expect(within(addDialog).getByLabelText(strings.links.uriLabel)).toHaveValue("https://example.org/keep-me");

        await user.click(within(addDialog).getByRole("button", { name: strings.links.add }));
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      });

      it("keeps input and tab on applyEdit rejection in edit mode, then closes when retry succeeds", async () => {
        const applyEdit = vi
          .fn()
          .mockRejectedValueOnce(new Error("boom"))
          .mockResolvedValueOnce(undefined);
        const { user } = setupEdit(applyEdit);

        const editDialog = await openEditDialog(user);
        const editUriInput = within(editDialog).getByLabelText(strings.links.uriLabel);
        fireEvent.change(editUriInput, { target: { value: "https://example.org/edited" } });
        await user.click(within(editDialog).getByRole("button", { name: strings.links.save }));

        expect(await within(editDialog).findByRole("alert")).toHaveTextContent(strings.links.editFailed);
        expect(within(editDialog).getByRole("tab", { name: strings.links.targetUri })).toHaveAttribute("aria-selected", "true");
        expect(within(editDialog).getByLabelText(strings.links.uriLabel)).toHaveValue("https://example.org/edited");

        await user.click(within(editDialog).getByRole("button", { name: strings.links.save }));
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      });

      it("blocks duplicate submissions while applyEdit is pending in both add and edit modes", async () => {
        const first = deferred<void>();
        const second = deferred<void>();
        const applyEdit = vi.fn().mockReturnValueOnce(first.promise).mockReturnValueOnce(second.promise);
        const { user } = setupEdit(applyEdit);

        // Add mode: double submit before settlement calls applyEdit once.
        const addDialog = await openAddDialog(user);
        const addForm = addDialog.querySelector("form")!;
        fireEvent.submit(addForm);
        fireEvent.submit(addForm);
        expect(applyEdit).toHaveBeenCalledTimes(1);
        await waitFor(() => expect(within(addDialog).getByRole("button", { name: strings.links.add })).toBeDisabled());
        first.resolve();
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());

        // Edit mode: double submit before settlement calls applyEdit once and disables Delete.
        const editDialog = await openEditDialog(user);
        const editForm = editDialog.querySelector("form")!;
        fireEvent.submit(editForm);
        fireEvent.submit(editForm);
        expect(applyEdit).toHaveBeenCalledTimes(2);
        await waitFor(() => {
          expect(within(editDialog).getByRole("button", { name: strings.links.save })).toBeDisabled();
          expect(within(editDialog).getByRole("button", { name: strings.links.delete })).toBeDisabled();
        });
        second.resolve();
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
      });

      it("ignores stale pending results after cancelling and opening a new dialog, or switching documents", async () => {
        const first = deferred<void>();
        const second = deferred<void>();
        const third = deferred<void>();
        const applyEdit = vi
          .fn()
          .mockReturnValueOnce(first.promise)
          .mockReturnValueOnce(second.promise)
          .mockReturnValueOnce(third.promise);
        const { user, rerender } = setupEdit(applyEdit);

        // Cancel while pending -> shows hint on late rejection when no new dialog is open.
        const firstDialog = await openAddDialog(user);
        await user.click(within(firstDialog).getByRole("button", { name: strings.links.add }));
        await user.keyboard("{Escape}");
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
        first.reject(new Error("late failure"));
        await waitFor(() => expect(statusText()).toContain(strings.annotations.failed));

        // Cancel while pending, open a second dialog (edit mode) -> stale success must not close it.
        const addAgain = await openAddDialog(user);
        await user.click(within(addAgain).getByRole("button", { name: strings.links.add }));
        await user.click(within(addAgain).getByRole("button", { name: strings.links.cancel }));
        const editDialog = await openEditDialog(user);
        second.resolve();
        await act(async () => {
          await Promise.resolve();
        });
        expect(screen.getByRole("dialog", { name: strings.links.editTitle })).toBeInTheDocument();

        // Cancel while pending on doc 1, switch to doc 2, open dialog on doc 2 -> old rejection must not affect doc 2.
        await user.click(within(editDialog).getByRole("button", { name: strings.links.save }));
        rerender(
          <ReaderShell
            state={{ kind: "open", document: { ...demoDocument, doc: 99, session: 2 } }}
            onOpen={vi.fn()}
            loadingDelayMs={0}
            editingApi={{
              applyEdit,
              undo: vi.fn().mockResolvedValue(undefined),
              redo: vi.fn().mockResolvedValue(undefined),
              recover: vi.fn().mockResolvedValue(undefined),
              discardRecovered: vi.fn().mockResolvedValue(undefined),
            }}
          />,
        );
        await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
        const doc2Dialog = await openAddDialog(user);
        third.reject(new Error("stale doc 1 error"));
        await act(async () => {
          await Promise.resolve();
        });
        expect(screen.getByRole("dialog", { name: strings.links.addTitle })).toBeInTheDocument();
        expect(within(doc2Dialog).queryByRole("alert")).not.toBeInTheDocument();
        expect(screen.getByRole("contentinfo", { hidden: true }).textContent ?? "").not.toContain(
          strings.annotations.failed,
        );
      });
    });
  });

  it("on narrow windows the sidebar starts closed, floats, and closes when the page is used", async () => {
    const original = window.innerWidth;
    Object.defineProperty(window, "innerWidth", { configurable: true, value: 800 });
    try {
      const { user } = renderShell(openState);
      expect(screen.queryByRole("complementary")).not.toBeInTheDocument();

      await user.keyboard("{F4}");
      expect(screen.getByRole("complementary")).toBeInTheDocument();
      await user.pointer({ keys: "[MouseLeft]", target: screen.getByRole("main") });
      expect(screen.queryByRole("complementary")).not.toBeInTheDocument();
    } finally {
      Object.defineProperty(window, "innerWidth", { configurable: true, value: original });
    }
  });

  it("F4 toggles the sidebar", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{F4}");
    expect(screen.queryByRole("complementary")).not.toBeInTheDocument();
    await user.keyboard("{F4}");
    expect(screen.getByRole("complementary")).toBeInTheDocument();
  });

  it("Ctrl+/ lists every shortcut", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{Control>}/{/Control}");
    const dialog = await screen.findByRole("dialog", { name: strings.shortcuts.title });
    expect(within(dialog).getByText(strings.shortcuts.descriptions.open)).toBeInTheDocument();
    expect(within(dialog).getByText("Ctrl+O")).toBeInTheDocument();
  });

  it("Ctrl+K opens the command palette, and Enter executes a command (B5-06)", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{Control>}k{/Control}");
    const dialog = await screen.findByRole("dialog", { name: strings.commands.palette });
    expect(dialog).toBeInTheDocument();

    const input = within(dialog).getByRole("combobox");
    expect(input).toHaveFocus();

    await user.type(input, "順時針旋轉");
    await user.keyboard("{Enter}");

    await waitFor(() => expect(screen.queryByRole("dialog", { name: strings.commands.palette })).not.toBeInTheDocument());
  });

  it("Ctrl+K does not open command palette on top of another open dialog", async () => {
    const { user } = renderShell(openState);

    // Open shortcuts dialog with Ctrl+/
    await user.keyboard("{Control>}/{/Control}");
    expect(await screen.findByRole("dialog", { name: strings.shortcuts.title })).toBeInTheDocument();

    // Press Ctrl+K
    await user.keyboard("{Control>}k{/Control}");
    expect(screen.queryByRole("dialog", { name: strings.commands.palette })).not.toBeInTheDocument();
  });

  it("proves command conditions are defined in a single source: print permission simultaneously disables MoreMenu and CommandPalette with the same reason", async () => {
    const restrictedDoc: ShellDocument = {
      ...demoDocument,
      permissions: {
        ...demoDocument.permissions,
        print: false,
      },
    };
    const { user } = renderShell({ kind: "open", document: restrictedDoc });

    // 1. Check MoreMenu: print is disabled with "作者不允許"
    const moreButton = screen.getByRole("button", { name: strings.toolbar.more });
    await user.click(moreButton);

    const menu = await screen.findByRole("menu");
    const printMenuItem = within(menu).getByRole("menuitem", { name: /列印…/ });
    expect(printMenuItem).toHaveAttribute("data-disabled");
    expect(within(printMenuItem).getByText(strings.permissions.notAllowed)).toBeInTheDocument();

    // Close MoreMenu by pressing Escape
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("menu")).not.toBeInTheDocument());

    // 2. Check CommandPalette: print is disabled with the exact same reason "作者不允許"
    await user.keyboard("{Control>}k{/Control}");
    const palette = await screen.findByRole("dialog", { name: strings.commands.palette });
    const input = within(palette).getByRole("combobox");
    await user.type(input, "列印…");

    const printOption = within(palette).getByRole("option", { name: /列印…/ });
    expect(printOption).toHaveAttribute("aria-disabled", "true");
    expect(printOption).toHaveTextContent(strings.permissions.notAllowed);
  });

  it("executing shortcuts command from command palette keeps focus inside shortcuts dialog (B5-06 suggestion)", async () => {
    const { user } = renderShell(openState);

    // Open command palette with Ctrl+K
    await user.keyboard("{Control>}k{/Control}");
    const paletteDialog = await screen.findByRole("dialog", { name: strings.commands.palette });
    expect(paletteDialog).toBeInTheDocument();

    const input = within(paletteDialog).getByRole("combobox");
    await user.type(input, "快捷鍵");
    await user.keyboard("{Enter}");

    // Palette closes, shortcuts dialog opens
    await waitFor(() => expect(screen.queryByRole("dialog", { name: strings.commands.palette })).not.toBeInTheDocument());
    const shortcutsDialog = await screen.findByRole("dialog", { name: strings.shortcuts.title });
    expect(shortcutsDialog).toBeInTheDocument();

    // Wait a tick for any focus restore timeouts
    await new Promise((r) => setTimeout(r, 50));

    // Focus is inside the shortcuts dialog
    expect(shortcutsDialog.contains(document.activeElement)).toBe(true);
  });

  it("document shortcuts do nothing without a document", async () => {
    const { user } = renderShell({ kind: "empty" });
    await user.keyboard("{Control>}f{/Control}");
    expect(screen.queryByRole("search")).not.toBeInTheDocument();
  });
});

describe("selecting and copying text (MVP-15)", () => {
  // "Hello world" 72 pt from the left and 100 pt from the top, 6 pt per character; the second
  // page is scanned (no text).
  const hello: PageText = {
    lines: [
      {
        text: "Hello world",
        quad: { ul: { x: 72, y: 100 }, ur: { x: 138, y: 100 }, ll: { x: 72, y: 112 }, lr: { x: 138, y: 112 } },
        edges: Array.from({ length: 12 }, (_, i) => i * 6),
      },
    ],
    truncated: false,
    recognised: false,
  };
  const scanned: PageText = { lines: [], truncated: false, recognised: false };

  /** Client coordinates of a point on a page, in page points, at 100% (jsdom puts the view at 0, 0). */
  const at = (index: number, x: number, y: number) => {
    const layout = layoutPages(demoDocument.pages, 0, 1);
    const box = layout.boxes[index]!;
    return {
      clientX: pageLeft(box, contentWidth(layout, 1000)) + (x * 4) / 3,
      clientY: box.top + (y * 4) / 3,
    };
  };

  async function setup(
    permissions: DocumentPermissions = demoDocument.permissions,
    document: Partial<ShellDocument> = {},
    props: Partial<Parameters<typeof ReaderShell>[0]> = {},
  ) {
    const textApi = {
      getPageText: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? hello : scanned)),
    } satisfies TextApi;
    const utils = renderShell(
      { kind: "open", document: { ...demoDocument, doc: 5, permissions, ...document } },
      { textApi, ...props },
    );
    // The clipboard stub lives as long as the window: start every test from something known.
    await navigator.clipboard.writeText("before");
    // 100%: a page point is 4/3 CSS pixels.
    await utils.user.keyboard("{Control>}1{/Control}");
    const canvas = screen.getByRole("main");
    Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
    Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
    act(() => canvas.dispatchEvent(new Event("scroll")));
    // The first two pages' text is asked for once they have been in view for a moment.
    await waitFor(() => expect(textApi.getPageText).toHaveBeenCalledWith(5, 1));
    await act(async () => {});
    const pages = screen.getByRole("img", { name: "第 1 頁" }).parentElement!;
    const selectHello = () => {
      fireEvent.mouseDown(pages, { button: 0, detail: 1, ...at(0, 73, 106) });
      fireEvent.mouseMove(window, at(0, 101, 106));
      fireEvent.mouseUp(window);
    };
    return { ...utils, pages, selectHello, textApi };
  }

  it("Ctrl+C copies the selected text", async () => {
    const { user, selectHello } = await setup();
    selectHello();
    await user.keyboard("{Control>}c{/Control}");
    await waitFor(async () => expect(await navigator.clipboard.readText()).toBe("Hello"));
  });

  it("a sensitive document's text goes on the clipboard through the main process, not the page (B3-05)", async () => {
    const sensitiveApi = fakeSensitiveApi();
    const { user, pages, selectHello } = await setup(demoDocument.permissions, { sensitive: true }, { sensitiveApi });
    expect(statusText()).toContain(strings.sensitive.badge);
    selectHello();
    await user.keyboard("{Control>}c{/Control}");
    await waitFor(() => expect(sensitiveApi.copy).toHaveBeenCalledWith("Hello"));
    // The right-click menu's "copy" too.
    fireEvent.contextMenu(pages, at(0, 80, 106));
    await user.click(await screen.findByRole("menuitem", { name: /複製/ }));
    await waitFor(() => expect(sensitiveApi.copy).toHaveBeenCalledTimes(2));
    await act(async () => {});
    expect(await navigator.clipboard.readText()).toBe("before");
  });

  it("says so when the clipboard would not take a sensitive document's text", async () => {
    const sensitiveApi = fakeSensitiveApi();
    sensitiveApi.copy.mockRejectedValue({ code: "fileInUse", message: "x" });
    const { user, selectHello } = await setup(demoDocument.permissions, { sensitive: true }, { sensitiveApi });
    selectHello();
    await user.keyboard("{Control>}c{/Control}");
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(strings.sensitive.copyFailed));
    expect(await navigator.clipboard.readText()).toBe("before");
  });

  it("what the WebView itself would copy or cut is taken over while a sensitive document is shown", async () => {
    const sensitiveApi = fakeSensitiveApi();
    const { user } = await setup(demoDocument.permissions, { sensitive: true }, { sensitiveApi });
    await user.keyboard("{Control>}f{/Control}");
    const field = await screen.findByRole("textbox", { name: strings.search.placeholder });
    await user.type(field, "合約 secret");
    (field as HTMLInputElement).setSelectionRange(3, 9);
    fireEvent.copy(field);
    expect(sensitiveApi.copy).toHaveBeenLastCalledWith("secret");
    expect(field).toHaveValue("合約 secret");
    fireEvent.cut(field);
    expect(sensitiveApi.copy).toHaveBeenCalledTimes(2);
    // Cut: the field lost what was cut, as typing would have done.
    await waitFor(() => expect(field).toHaveValue("合約 "));
  });

  it("Ctrl+C in a text field copies the field's text, not the page's", async () => {
    const { user, selectHello } = await setup();
    selectHello();
    await user.click(screen.getByRole("textbox", { name: strings.toolbar.pageNumber }));
    await user.keyboard("{Control>}c{/Control}");
    await act(async () => {});
    expect(await navigator.clipboard.readText()).not.toBe("Hello");
  });

  it("right-clicking the document offers to copy, once something is selected", async () => {
    const { user, pages, selectHello } = await setup();
    fireEvent.contextMenu(pages, at(0, 80, 106));
    expect(await screen.findByRole("menuitem", { name: /複製/ })).toHaveAttribute("aria-disabled", "true");
    await user.keyboard("{Escape}");

    selectHello();
    fireEvent.contextMenu(pages, at(0, 80, 106));
    const copy = await screen.findByRole("menuitem", { name: /複製/ });
    expect(copy).not.toHaveAttribute("aria-disabled", "true");
    await user.click(copy);
    await waitFor(async () => expect(await navigator.clipboard.readText()).toBe("Hello"));
  });

  it("when the author forbids copying, the text can be selected but not copied, and the app says why (MVP-19)", async () => {
    const { user, pages, selectHello } = await setup({ copy: false, print: true, printHighQuality: true, modify: true, assemble: true, annotate: true, fillForms: true });
    expect(statusText()).toContain("已限制：不可複製");
    selectHello();
    expect(document.querySelectorAll("[data-selection] polygon")).toHaveLength(1);

    await user.keyboard("{Control>}c{/Control}");
    expect(screen.getByRole("status")).toHaveTextContent(strings.permissions.copyBlocked);
    fireEvent.contextMenu(pages, at(0, 80, 106));
    const copy = await screen.findByRole("menuitem", { name: /複製/ });
    expect(copy).toHaveAttribute("aria-disabled", "true");
    expect(copy).toHaveTextContent(strings.permissions.notAllowed);
    await act(async () => {});
    expect(await navigator.clipboard.readText()).toBe("before");
  });

  it("says for a while that a scanned page has no text to select", async () => {
    const { pages } = await setup();
    vi.useFakeTimers();
    try {
      fireEvent.mouseDown(pages, { button: 0, detail: 1, ...at(1, 100, 100) });
      fireEvent.mouseMove(window, at(1, 200, 200));
      fireEvent.mouseUp(window);
      expect(statusText()).toContain(strings.text.noTextLayer);
      act(() => vi.advanceTimersByTime(4000));
      expect(statusText()).not.toContain(strings.text.noTextLayer);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("printing (MVP-17)", () => {
  const originals = { toBlob: HTMLCanvasElement.prototype.toBlob, create: URL.createObjectURL, revoke: URL.revokeObjectURL };
  afterEach(() => {
    HTMLCanvasElement.prototype.toBlob = originals.toBlob;
    URL.createObjectURL = originals.create;
    URL.revokeObjectURL = originals.revoke;
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  function setup(permissions: DocumentPermissions = demoDocument.permissions) {
    // jsdom has no canvas, ImageData or blob URLs, and cannot print.
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
      putImageData: vi.fn(),
    } as unknown as CanvasRenderingContext2D);
    HTMLCanvasElement.prototype.toBlob = function (callback: BlobCallback) {
      callback(new Blob(["png"], { type: "image/png" }));
    };
    vi.stubGlobal("ImageData", class {});
    let made = 0;
    URL.createObjectURL = vi.fn(() => `blob:page-${++made}`);
    const revoke = vi.fn();
    URL.revokeObjectURL = revoke;
    const print = vi.spyOn(window, "print").mockImplementation(() => {});
    const renderer = {
      render: vi.fn<PageRenderer["render"]>(() => ({
        result: Promise.resolve({ width: 1, height: 1, pixels: new Uint8ClampedArray(4) }),
        cancel: vi.fn(),
      })),
    } satisfies PageRenderer;
    const utils = renderShell({ kind: "open", document: { ...demoDocument, doc: 5, permissions } }, { renderer });
    const printed = (scale = PRINT_SCALE) =>
      renderer.render.mock.calls
        .map(([args]) => args)
        .filter((args) => args.scale === scale)
        .map((args) => [args.pageIndex, args.rotation]);
    return { ...utils, print, revoke, printed };
  }

  it("Ctrl+P asks which pages, renders them unturned and opens the system's print dialog", async () => {
    const { user, print, revoke, printed } = setup();
    // The view's rotation does not reach the paper.
    await user.keyboard("{Control>}]{/Control}");
    await user.keyboard("{Control>}p{/Control}");
    const dialog = await screen.findByRole("dialog", { name: strings.print.title });
    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "3, 2");
    await user.click(within(dialog).getByRole("button", { name: strings.print.next }));

    await waitFor(() => expect(print).toHaveBeenCalledTimes(1));
    expect(printed()).toEqual([
      [1, "none"],
      [2, "none"],
    ]);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    const images = document.querySelectorAll("[data-print-pages] img");
    expect(Array.from(images, (image) => image.getAttribute("data-page"))).toEqual(["2", "3"]);

    // The system's dialog closed: the pages go away and their memory is freed.
    act(() => window.dispatchEvent(new Event("afterprint")));
    expect(document.querySelector("[data-print-pages]")).toBeNull();
    expect(revoke).toHaveBeenCalledTimes(2);
  });

  it("explains a page range that is not in the document", async () => {
    const { user, print } = setup();
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: /列印/ }));
    const dialog = await screen.findByRole("dialog", { name: strings.print.title });
    await user.type(within(dialog).getByRole("textbox", { name: strings.print.pages }), "13");
    await user.click(within(dialog).getByRole("button", { name: strings.print.next }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.print.invalid(12));
    expect(print).not.toHaveBeenCalled();
  });

  it("when the author forbids printing, the menu item says so and Ctrl+P explains (MVP-19)", async () => {
    const { user, print } = setup({ copy: true, print: false, printHighQuality: false, modify: true, assemble: true, annotate: true, fillForms: true });
    expect(statusText()).toContain("已限制：不可列印");
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const item = await screen.findByRole("menuitem", { name: /列印/ });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.keyboard("{Escape}");

    expect(fireEvent.keyDown(window, { key: "p", ctrlKey: true })).toBe(false);
    expect(screen.getByRole("status")).toHaveTextContent(strings.permissions.printBlocked);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(print).not.toHaveBeenCalled();
  });

  it("when the author allows only low-resolution printing, pages print at 150 dpi and the dialog says so", async () => {
    const { user, print, printed } = setup({ copy: true, print: true, printHighQuality: false, modify: true, assemble: true, annotate: true, fillForms: true });
    expect(statusText()).toContain("已限制：只能低解析度列印");
    await user.keyboard("{Control>}p{/Control}");
    const dialog = await screen.findByRole("dialog", { name: strings.print.title });
    expect(dialog).toHaveTextContent(strings.permissions.lowResNote(150));
    await user.click(within(dialog).getByRole("radio", { name: strings.print.current(1) }));
    await user.click(within(dialog).getByRole("button", { name: strings.print.next }));

    await waitFor(() => expect(print).toHaveBeenCalledTimes(1));
    expect(printed(printScale(150))).toEqual([[0, "none"]]);
    expect(printed()).toEqual([]);
  });

  it("demo data cannot be printed, and Ctrl+P never prints the app itself", () => {
    renderShell(openState);
    expect(fireEvent.keyDown(window, { key: "p", ctrlKey: true })).toBe(false);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});

describe("recently opened files (#73)", () => {
  function fakeRecentApi(initial: RecentFile[]) {
    let files = [...initial];
    return {
      list: vi.fn(() => Promise.resolve(files)),
      open: vi.fn<RecentApi["open"]>(() => Promise.resolve()),
      remove: vi.fn((id: number) => {
        files = files.filter((file) => file.id !== id);
        return Promise.resolve(files);
      }),
      clear: vi.fn(() => {
        files = [];
        return Promise.resolve();
      }),
      clearExclusions: vi.fn(() => Promise.resolve()),
      isRecorded: vi.fn<RecentApi["isRecorded"]>(() => Promise.resolve(true)),
      setRecorded: vi.fn<RecentApi["setRecorded"]>(() => Promise.resolve()),
    } satisfies RecentApi;
  }

  const listed = () =>
    within(screen.getByRole("region", { name: strings.recent.title }))
      .queryAllByRole("button", { name: /\.pdf$/ })
      .map((button) => button.textContent);

  it("the start screen lists them by name and opens one by its id", async () => {
    const recentApi = fakeRecentApi([
      { id: 7, displayName: "報告.pdf" },
      { id: 3, displayName: "合約.pdf" },
    ]);
    const { user } = renderShell({ kind: "empty" }, { recentApi });
    expect(await screen.findByRole("heading", { name: strings.recent.title })).toBeInTheDocument();
    expect(listed()).toEqual(["報告.pdf", "合約.pdf"]);
    await user.click(screen.getByRole("button", { name: "合約.pdf" }));
    expect(recentApi.open).toHaveBeenCalledWith(3);
  });

  it("says when a file is gone, and lists what is left", async () => {
    const recentApi = fakeRecentApi([{ id: 1, displayName: "舊.pdf" }]);
    recentApi.open.mockImplementation(() => {
      recentApi.list.mockResolvedValue([]);
      return Promise.reject({ code: "unreadable", message: "gone" });
    });
    const { user } = renderShell({ kind: "empty" }, { recentApi });
    await user.click(await screen.findByRole("button", { name: "舊.pdf" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(strings.recent.missing("舊.pdf"));
    await waitFor(() => expect(listed()).toEqual([]));
  });

  it("removes one file, or clears the list", async () => {
    const recentApi = fakeRecentApi([
      { id: 1, displayName: "a.pdf" },
      { id: 2, displayName: "b.pdf" },
    ]);
    const { user } = renderShell({ kind: "empty" }, { recentApi });
    await user.click(await screen.findByRole("button", { name: strings.recent.remove("a.pdf") }));
    expect(recentApi.remove).toHaveBeenCalledWith(1);
    await waitFor(() => expect(listed()).toEqual(["b.pdf"]));

    await user.click(screen.getByRole("button", { name: strings.recent.clear }));
    expect(recentApi.clear).toHaveBeenCalled();
    await waitFor(() => expect(screen.queryByRole("heading", { name: strings.recent.title })).toBeNull());
  });

  it("an empty list shows nothing", async () => {
    const recentApi = fakeRecentApi([]);
    renderShell({ kind: "empty" }, { recentApi });
    await waitFor(() => expect(recentApi.list).toHaveBeenCalled());
    expect(screen.queryByRole("heading", { name: strings.recent.title })).toBeNull();
  });

  it("「不記錄此檔案」 asks the main process when the menu opens, and changes it", async () => {
    const recentApi = fakeRecentApi([]);
    const { user } = renderShell({ kind: "open", document: { ...demoDocument, doc: 5 } }, { recentApi });
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await waitFor(() => expect(recentApi.isRecorded).toHaveBeenCalledWith(5));
    const item = await screen.findByRole("menuitemcheckbox", { name: strings.menu.dontRecord });
    await waitFor(() => expect(item).not.toHaveAttribute("aria-disabled", "true"));
    expect(item).toHaveAttribute("aria-checked", "false");

    await user.click(item);
    expect(recentApi.setRecorded).toHaveBeenCalledWith(5, false);
    await waitFor(() => expect(item).toHaveAttribute("aria-checked", "true"));
  });

  it("a sensitive file is never recorded: the menu offers to take its mark out instead (B3-05)", async () => {
    const recentApi = fakeRecentApi([]);
    const sensitiveApi = fakeSensitiveApi();
    const { user } = renderShell(
      { kind: "open", document: { ...demoDocument, doc: 5, sensitive: true } },
      { recentApi, sensitiveApi },
    );
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const unmark = await screen.findByRole("menuitem", { name: strings.menu.unmarkSensitive });
    expect(screen.queryByRole("menuitemcheckbox", { name: strings.menu.dontRecord })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: strings.menu.markSensitive })).toBeNull();
    await user.click(unmark);
    expect(await screen.findByRole("dialog", { name: strings.sensitive.unmarkTitle })).toBeInTheDocument();
    expect(sensitiveApi.check).toHaveBeenCalledWith(5);
  });

  it("a sensitive file's thumbnails are page frames, never its pages drawn small (B3-10)", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    const renderer = {
      render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
    } satisfies PageRenderer;
    const { user } = renderShell(
      { kind: "open", document: { ...demoDocument, doc: 5, sensitive: true } },
      { renderer, sensitiveApi: fakeSensitiveApi() },
    );
    await user.click(screen.getByRole("tab", { name: strings.sidebar.thumbnailsTab }));
    const sidebar = screen.getByRole("complementary", { name: strings.sidebar.label });
    expect(within(sidebar).getByRole("note")).toHaveTextContent(strings.sidebar.thumbnailsSensitive);
    const list = within(sidebar).getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
    expect(within(list).getAllByRole("option").length).toBeGreaterThan(0);
    expect(list.querySelector("canvas")).toBeNull();
  });

  it("an ordinary file's thumbnails are its pages drawn small", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    const renderer = {
      render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
    } satisfies PageRenderer;
    const { user } = renderShell({ kind: "open", document: { ...demoDocument, doc: 5 } }, { renderer });
    await user.click(screen.getByRole("tab", { name: strings.sidebar.thumbnailsTab }));
    const sidebar = screen.getByRole("complementary", { name: strings.sidebar.label });
    expect(within(sidebar).queryByText(strings.sidebar.thumbnailsSensitive)).toBeNull();
    const list = within(sidebar).getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
    expect(list.querySelector("canvas")).not.toBeNull();
  });

  it("an ordinary file can be marked as sensitive from the menu (B3-05)", async () => {
    const sensitiveApi = fakeSensitiveApi();
    const { user } = renderShell({ kind: "open", document: { ...demoDocument, doc: 5 } }, { sensitiveApi });
    expect(statusText()).not.toContain(strings.sensitive.badge);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.markSensitive }));
    const dialog = await screen.findByRole("dialog", { name: strings.sensitive.markTitle });
    await user.click(await within(dialog).findByRole("button", { name: strings.sensitive.mark }));
    expect(sensitiveApi.set).toHaveBeenCalledWith(5, true, null);
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent(strings.sensitive.marked));
  });

  it("demo data has no recent files to record", async () => {
    const { user } = renderShell(openState);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await screen.findByRole("menuitem", { name: new RegExp(strings.menu.about) });
    expect(screen.queryByRole("menuitemcheckbox", { name: strings.menu.dontRecord })).toBeNull();
  });
});

describe("accessibility", () => {
  it("every toolbar control has an accessible name", () => {
    renderShell(openState);

    const toolbar = screen.getByRole("toolbar");
    for (const control of [
      ...within(toolbar).getAllByRole("button"),
      ...within(toolbar).getAllByRole("textbox"),
      ...within(toolbar).getAllByRole("combobox"),
    ]) {
      expect(control).toHaveAccessibleName();
    }
  });

  it("the toolbar can be walked with Tab", async () => {
    const { user } = renderShell(openState);

    await user.tab();
    expect(screen.getByRole("button", { name: strings.toolbar.toggleSidebar })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("button", { name: strings.toolbar.open })).toHaveFocus();
    await user.tab();
    expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveFocus();
  });

  it("F6 moves focus between regions", async () => {
    const { user } = renderShell(openState);

    await user.keyboard("{F6}");
    expect(screen.getByRole("button", { name: strings.toolbar.toggleSidebar })).toHaveFocus();
    await user.keyboard("{F6}");
    expect(document.activeElement?.closest("[data-region]")?.getAttribute("data-region")).toBe("banner");
    await user.keyboard("{F6}");
    expect(document.activeElement?.closest("[data-region]")?.getAttribute("data-region")).toBe("sidebar");
  });
});

describe("theme", () => {
  it("follows the system by default", () => {
    mediaQuery.matches = true;
    renderShell(openState);
    expect(document.documentElement).toHaveClass("dark");
  });

  it("light overrides a dark system theme", async () => {
    mediaQuery.matches = true;
    const { user } = renderShell(openState);

    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitemradio", { name: strings.menu.themeLight }));
    expect(document.documentElement).not.toHaveClass("dark");
  });

  it("dark overrides a light system theme", async () => {
    const { user } = renderShell(openState);
    expect(document.documentElement).not.toHaveClass("dark");

    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitemradio", { name: strings.menu.themeDark }));
    expect(document.documentElement).toHaveClass("dark");
  });

  it("about states the privacy promise and the app's version", async () => {
    const { user } = renderShell(openState);

    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.about }));
    const dialog = await screen.findByRole("dialog", { name: strings.about.title });
    for (const line of strings.about.privacy) {
      expect(within(dialog).getByText(line)).toBeInTheDocument();
    }
    // This build's version, and the tag of its source (ADR 0011, #398).
    expect(within(dialog).getByText(strings.about.version(APP_VERSION))).toBeInTheDocument();
    expect(within(dialog).getByText(strings.about.sourceTag(APP_VERSION))).toBeInTheDocument();
    // Screen-reader text comes from the string table too.
    expect(within(dialog).getByRole("button", { name: strings.close })).toBeInTheDocument();
  });

  it("set as default opens Windows Settings through the main process", async () => {
    const systemApi = { openDefaultAppsSettings: vi.fn(() => Promise.resolve()) };
    const { user } = renderShell({ kind: "empty" }, { systemApi });

    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.setDefault }));

    expect(systemApi.openDefaultAppsSettings).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("dialog", { name: strings.defaultApp.failedTitle })).not.toBeInTheDocument();
  });

  it("explains how to set the default by hand when Settings cannot be opened", async () => {
    const systemApi = { openDefaultAppsSettings: vi.fn(() => Promise.reject(new Error("no settings"))) };
    const { user } = renderShell({ kind: "empty" }, { systemApi });

    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.setDefault }));

    const dialog = await screen.findByRole("dialog", { name: strings.defaultApp.failedTitle });
    expect(within(dialog).getByText(strings.defaultApp.failedHelp)).toBeInTheDocument();
  });

  it("marking found personal data sends an addRedactionGroup edit for each match with all its rects", async () => {
    const applyEdit = vi.fn().mockResolvedValue(undefined);
    const editingApi: Partial<EditingApi> = {
      applyEdit,
      undo: vi.fn(),
      redo: vi.fn(),
      recover: vi.fn(),
      discardRecovered: vi.fn(),
    };
    const sampleMatches: PersonalDataMatches = {
      matches: [
        {
          category: "taiwanId",
          page: 0,
          rects: [
            { x0: 10, y0: 10, x1: 50, y1: 20 },
            { x0: 10, y0: 25, x1: 60, y1: 35 },
          ],
          preview: "A12****789",
        },
        {
          category: "mobilePhone",
          page: 0,
          rects: [{ x0: 100, y0: 100, x1: 200, y1: 120 }],
          preview: "0912****78",
        },
      ],
      hasMore: false,
    };
    const annotationsApi: Partial<AnnotationsApi> = {
      findPersonalData: vi.fn().mockResolvedValue(sampleMatches),
      getPageAnnotations: vi.fn().mockResolvedValue([]),
    };

    const { user } = renderShell(
      { kind: "open", document: { ...demoDocument, doc: 5 } },
      {
        editingApi: editingApi as EditingApi,
        annotationsApi: annotationsApi as AnnotationsApi,
      },
    );

    // Switch to redaction tab
    await user.click(screen.getByRole("tab", { name: strings.redaction.tab }));
    // Open find personal data dialog
    await user.click(screen.getByRole("button", { name: strings.redaction.findPersonalData }));

    expect(await screen.findByRole("dialog", { name: strings.redaction.findPersonalDataDialog.title })).toBeInTheDocument();

    // Search
    await user.click(screen.getByRole("button", { name: strings.redaction.findPersonalDataDialog.startSearch }));
    await screen.findByText(strings.redaction.findPersonalDataDialog.matchesFound(2));

    // Mark selected (all 2 selected by default)
    await user.click(screen.getByRole("button", { name: strings.redaction.findPersonalDataDialog.markSelected(2) }));

    expect(applyEdit).toHaveBeenCalledTimes(2);
    // First match has 2 rects, sent together in one addRedactionGroup edit
    expect(applyEdit).toHaveBeenNthCalledWith(1, 5, {
      kind: "addRedactionGroup",
      page: 0,
      rects: [
        { x0: 10, y0: 10, x1: 50, y1: 20 },
        { x0: 10, y0: 25, x1: 60, y1: 35 },
      ],
    });
    // Second match has 1 rect, also sent as an addRedactionGroup edit
    expect(applyEdit).toHaveBeenNthCalledWith(2, 5, {
      kind: "addRedactionGroup",
      page: 0,
      rects: [{ x0: 100, y0: 100, x1: 200, y1: 120 }],
    });
  });

  it("compare text: disabled when only one tab open or copy disallowed, opens dialog when available", async () => {
    const compareApi = {
      compareText: vi.fn(),
      exportCompareText: vi.fn(),
    };
    const docState: ShellState = {
      kind: "open",
      document: { ...demoDocument, doc: 1 },
    };

    // 1. Only one tab open (otherTabs is empty):
    const first = renderShell(docState, { compareApi, otherTabs: [] });
    await first.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const blockedItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareText}`) });
    expect(blockedItem).toHaveAttribute("data-disabled");
    expect(blockedItem).toHaveTextContent(strings.compare.onlyOneTab);
    first.unmount();

    // 2. Copy disallowed:
    const copyBlockedState: ShellState = {
      kind: "open",
      document: {
        ...demoDocument,
        doc: 1,
        permissions: { ...demoDocument.permissions, copy: false },
      },
    };
    const second = renderShell(copyBlockedState, {
      compareApi,
      otherTabs: [{ tab: 2, doc: 20, displayName: "other.pdf", copyAllowed: true }],
    });
    await second.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const permBlockedItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareText}`) });
    expect(permBlockedItem).toHaveAttribute("data-disabled");
    expect(permBlockedItem).toHaveTextContent(strings.permissions.notAllowed);
    second.unmount();

    // 3. Enabled with other tabs and copy permitted:
    const third = renderShell(docState, {
      compareApi,
      otherTabs: [{ tab: 2, doc: 20, displayName: "other.pdf", copyAllowed: true }],
    });
    await third.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const readyItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareText}`) });
    expect(readyItem).not.toHaveAttribute("data-disabled");
    await third.user.click(readyItem);
    expect(await screen.findByRole("dialog", { name: strings.compare.title })).toBeInTheDocument();
  });

  it("compare visual: disabled when only one tab open, enabled even when copy disallowed, opens dialog when available", async () => {
    const docState: ShellState = {
      kind: "open",
      document: { ...demoDocument, doc: 1 },
    };

    // 1. Only one tab open (otherTabs is empty):
    const first = renderShell(docState, { otherTabs: [] });
    await first.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const blockedItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareVisual}`) });
    expect(blockedItem).toHaveAttribute("data-disabled");
    expect(blockedItem).toHaveTextContent(strings.compare.onlyOneTab);
    first.unmount();

    // 2. Copy disallowed (visual compare is NOT blocked by copy restriction):
    const copyBlockedState: ShellState = {
      kind: "open",
      document: {
        ...demoDocument,
        doc: 1,
        permissions: { ...demoDocument.permissions, copy: false },
      },
    };
    const second = renderShell(copyBlockedState, {
      otherTabs: [{ tab: 2, doc: 20, displayName: "other.pdf", copyAllowed: false, pages: [{ widthPt: 500, heightPt: 500 }] }],
    });
    await second.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const permItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareVisual}`) });
    expect(permItem).not.toHaveAttribute("data-disabled");
    await second.user.click(permItem);
    expect(await screen.findByRole("dialog", { name: strings.compare.visual.title })).toBeInTheDocument();
    second.unmount();

    // 3. Enabled with other tabs:
    const third = renderShell(docState, {
      otherTabs: [{ tab: 2, doc: 20, displayName: "other.pdf", copyAllowed: true, pages: [{ widthPt: 500, heightPt: 500 }] }],
    });
    await third.user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    const readyItem = await screen.findByRole("menuitem", { name: new RegExp(`^${strings.menu.compareVisual}`) });
    expect(readyItem).not.toHaveAttribute("data-disabled");
    await third.user.click(readyItem);
    expect(await screen.findByRole("dialog", { name: strings.compare.visual.title })).toBeInTheDocument();
  });

  describe("navigation history (B4-01)", () => {
    it("shows back and forward buttons in toolbar and navigates back and forward", async () => {
      const { user } = renderShell(openState);

      const backButton = screen.getByRole("button", { name: strings.toolbar.historyBack });
      const forwardButton = screen.getByRole("button", { name: strings.toolbar.historyForward });

      expect(backButton).toBeDisabled();
      expect(forwardButton).toBeDisabled();

      // Jump to page 5 via page input
      const pageInput = screen.getByRole("textbox", { name: strings.toolbar.pageNumber });
      await user.clear(pageInput);
      await user.type(pageInput, "5{Enter}");

      expect(pageInput).toHaveValue("5");
      expect(backButton).toBeEnabled();
      expect(forwardButton).toBeDisabled();

      // Click back button
      await user.click(backButton);
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("1");
      expect(backButton).toBeDisabled();
      expect(forwardButton).toBeEnabled();

      // Click forward button
      await user.click(forwardButton);
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("5");
      expect(backButton).toBeEnabled();
      expect(forwardButton).toBeDisabled();

      // Navigate with Alt+ArrowLeft
      fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("1");
      expect(backButton).toBeDisabled();
      expect(forwardButton).toBeEnabled();

      // Navigate with Alt+ArrowRight
      fireEvent.keyDown(window, { key: "ArrowRight", altKey: true });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("5");
      expect(backButton).toBeEnabled();
      expect(forwardButton).toBeDisabled();

      // Navigate with mouse button 3 (back)
      fireEvent.mouseDown(window, { button: 3 });
      fireEvent.mouseUp(window, { button: 3 });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("1");

      // Navigate with mouse button 4 (forward)
      fireEvent.mouseDown(window, { button: 4 });
      fireEvent.mouseUp(window, { button: 4 });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("5");
    });
  });

  describe("page layout (B4-02)", () => {
    it("switches page layout from the More menu", async () => {
      const { user } = renderShell(openState);
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));

      const singleRadio = await screen.findByRole("menuitemradio", { name: strings.menu.layoutSingle });
      const twoPageRadio = screen.getByRole("menuitemradio", { name: strings.menu.layoutTwoPage });
      const twoPageCoverRadio = screen.getByRole("menuitemradio", { name: strings.menu.layoutTwoPageCover });
      const continuousCheckbox = screen.getByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling });

      expect(singleRadio).toHaveAttribute("aria-checked", "true");
      expect(twoPageRadio).toHaveAttribute("aria-checked", "false");
      expect(twoPageCoverRadio).toHaveAttribute("aria-checked", "false");
      expect(continuousCheckbox).toHaveAttribute("aria-checked", "true");

      await user.click(twoPageCoverRadio);
    });
  });

  describe("non-continuous scrolling (#831)", () => {
    it("toggles continuous scrolling from More menu, keeps one row mounted, and restores state in navigation history", async () => {
      const { user } = renderShell(openState);
      const canvas = screen.getByRole("main", { name: strings.canvas.label });
      Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
      Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 1200 });
      act(() => canvas.dispatchEvent(new Event("scroll")));

      // Continuous by default: multiple pages mounted
      expect(screen.getAllByRole("img", { name: /^第 \d+ 頁$/ }).length).toBeGreaterThan(1);

      // Turn off continuous scrolling
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      const toggle = await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling });
      expect(toggle).toHaveAttribute("aria-checked", "true");
      await user.click(toggle);
      await user.keyboard("{Escape}");

      await waitFor(() => {
        expect(screen.getAllByRole("img", { name: /^第 \d+ 頁$/ })).toHaveLength(1);
      });
      expect(screen.getByRole("img", { name: "第 1 頁" })).toBeInTheDocument();

      // Jump to page 5 via page input (records page 1 with continuous=false in history)
      const pageInput = screen.getByRole("textbox", { name: strings.toolbar.pageNumber });
      await user.clear(pageInput);
      await user.type(pageInput, "5{Enter}");
      expect(screen.getByRole("img", { name: "第 5 頁" })).toBeInTheDocument();
      expect(screen.queryByRole("img", { name: "第 4 頁" })).not.toBeInTheDocument();

      // Re-enable continuous scrolling while on page 5
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      const toggleAgain = await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling });
      expect(toggleAgain).toHaveAttribute("aria-checked", "false");
      await user.click(toggleAgain);
      await user.keyboard("{Escape}");

      await waitFor(() => {
        expect(screen.getAllByRole("img", { name: /^第 \d+ 頁$/ }).length).toBeGreaterThan(1);
      });

      // Go back in navigation history (Alt+Left): returns to page 1 and restores continuous=false
      fireEvent.keyDown(window, { key: "ArrowLeft", altKey: true });
      await waitFor(() => {
        expect(screen.getAllByRole("img", { name: /^第 \d+ 頁$/ })).toHaveLength(1);
      });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("1");

      // Go forward (Alt+Right): returns to page 5 and restores continuous=true
      fireEvent.keyDown(window, { key: "ArrowRight", altKey: true });
      await waitFor(() => {
        expect(screen.getAllByRole("img", { name: /^第 \d+ 頁$/ }).length).toBeGreaterThan(1);
      });
      expect(screen.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("5");
    });

    it("keeps continuous scrolling state independent across documents/tabs", async () => {
      const firstDoc: ShellDocument = { ...demoDocument, doc: 10, session: 1, displayName: "a.pdf" };
      const secondDoc: ShellDocument = { ...demoDocument, doc: 20, session: 2, displayName: "b.pdf" };
      const { user, rerender } = renderShell({ kind: "open", document: firstDoc });

      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      await user.click(await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling }));
      await user.keyboard("{Escape}");

      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      expect(await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling })).toHaveAttribute(
        "aria-checked",
        "false",
      );
      await user.keyboard("{Escape}");

      // Opening a new session resets continuous scrolling to default (true)
      rerender(<ReaderShell state={{ kind: "open", document: secondDoc }} onOpen={vi.fn()} loadingDelayMs={0} />);
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      expect(await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling })).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });

    it("updates OCR pageNote when jumping via outline in non-continuous mode", async () => {
      const textApi: TextApi = {
        getPageText: vi.fn((_doc, page) =>
          Promise.resolve({ lines: [], truncated: false, recognised: page === 4 }),
        ),
      };
      const { user } = renderShell(
        { kind: "open", document: { ...demoDocument, doc: 5 } },
        { textApi },
      );
      const canvas = screen.getByRole("main", { name: strings.canvas.label });
      Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
      Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 1200 });
      act(() => canvas.dispatchEvent(new Event("scroll")));

      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
      await user.click(await screen.findByRole("menuitemcheckbox", { name: strings.menu.continuousScrolling }));
      await user.keyboard("{Escape}");

      await user.click(screen.getByRole("treeitem", { name: "第 2 章 方法" }));
      await waitFor(() => {
        expect(screen.getByRole("img", { name: "第 5 頁" })).toBeInTheDocument();
        expect(statusText()).toContain(strings.ocr.pageNote);
      });
    });
  });

  describe("XFDF export (B5-09)", () => {
    it("exports annotations as XFDF and reports outcome in status bar", async () => {
      const exportAnnotationsXfdf = vi.fn().mockResolvedValue({
        kind: "written",
        count: 5,
        skipped: 1,
        truncated: false,
      });
      const exportApi: ExportApi = {
        exportPages: vi.fn(),
        cancel: vi.fn(),
        exportAnnotationsXfdf,
      };

      const docState: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };
      const { user } = renderShell(docState, { exportApi });
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));

      const item = await screen.findByRole("menuitem", { name: strings.menu.exportXfdf });
      await user.click(item);

      expect(exportAnnotationsXfdf).toHaveBeenCalledWith({ doc: 5 });
      await waitFor(() => {
        expect(screen.getByRole("contentinfo")).toHaveTextContent("已匯出 5 個註解到 XFDF 檔。（略過 1 個不支援的項目）");
      });
    });

    it("reports empty annotations when exporting XFDF", async () => {
      const exportAnnotationsXfdf = vi.fn().mockResolvedValue({
        kind: "empty",
        skipped: 0,
      });
      const exportApi: ExportApi = {
        exportPages: vi.fn(),
        cancel: vi.fn(),
        exportAnnotationsXfdf,
      };

      const docState: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };
      const { user } = renderShell(docState, { exportApi });
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));

      const item = await screen.findByRole("menuitem", { name: strings.menu.exportXfdf });
      await user.click(item);

      await waitFor(() => {
        expect(screen.getByRole("contentinfo")).toHaveTextContent(strings.exportXfdf.empty);
      });
    });

    it("imports annotations from XFDF through the confirmation dialog and reports results", async () => {
      const pickXfdfImport = vi.fn().mockResolvedValue({
        kind: "ready",
        import: 7,
        count: 3,
        styleAdjusted: 1,
        skipped: {
          unsupportedKind: 1,
          reply: 0,
          pageOutOfRange: 0,
          invalidGeometry: 0,
          exceedsLimit: 0,
          fontUnavailable: 0,
        },
        sourceName: "other.pdf",
        documentName: "demo.pdf",
        nameMismatch: true,
      });
      const applyEdit = vi.fn().mockResolvedValue(undefined);
      const exportApi: ExportApi = {
        exportPages: vi.fn(),
        cancel: vi.fn(),
        pickXfdfImport,
      };
      const editingApi = {
        applyEdit,
        undo: vi.fn(),
        redo: vi.fn(),
        recover: vi.fn(),
        discardRecovered: vi.fn(),
      };

      const docState: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };
      const { user } = renderShell(docState, { exportApi, editingApi });
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));

      const item = await screen.findByRole("menuitem", { name: strings.menu.importXfdf });
      await user.click(item);

      expect(pickXfdfImport).toHaveBeenCalledWith({ doc: 5 });
      const dialog = await screen.findByRole("dialog");
      expect(dialog).toHaveTextContent(strings.importXfdf.readyCount(3));
      expect(dialog).toHaveTextContent(strings.importXfdf.nameMismatch("other.pdf", "demo.pdf"));

      // The command palette does not open over the question (#939).
      await user.keyboard("{Control>}k{/Control}");
      expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
      expect(screen.getAllByRole("dialog")).toEqual([dialog]);

      await user.click(screen.getByRole("button", { name: strings.importXfdf.confirmAnyway }));
      expect(applyEdit).toHaveBeenCalledWith(5, { kind: "importAnnotations", import: 7 });

      await waitFor(() => {
        expect(screen.getByRole("contentinfo")).toHaveTextContent("已匯入 3 個註解。（略過 1 個）（1 個換成最接近的樣式）");
      });
    });

    it("disables XFDF import and shows the reason when the author forbids annotations", async () => {
      const pickXfdfImport = vi.fn();
      const exportApi: ExportApi = {
        exportPages: vi.fn(),
        cancel: vi.fn(),
        pickXfdfImport,
      };
      const editingApi = {
        applyEdit: vi.fn(),
        undo: vi.fn(),
        redo: vi.fn(),
        recover: vi.fn(),
        discardRecovered: vi.fn(),
      };

      const docState: ShellState = {
        kind: "open",
        document: {
          ...demoDocument,
          doc: 5,
          permissions: {
            print: true,
            printHighQuality: true,
            copy: true,
            modify: true,
            annotate: false,
            fillForms: true,
            assemble: true,
          },
        },
      };
      const { user } = renderShell(docState, { exportApi, editingApi });
      await user.click(screen.getByRole("button", { name: strings.toolbar.more }));

      const item = await screen.findByRole("menuitem", {
        name: new RegExp(strings.menu.importXfdf),
      });
      expect(item).toHaveAttribute("aria-disabled", "true");
      expect(item).toHaveTextContent(strings.permissions.notAllowed);
    });
  });
});
