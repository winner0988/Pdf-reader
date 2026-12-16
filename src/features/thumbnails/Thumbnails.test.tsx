import { useLayoutEffect, useRef } from "react";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";

import {
  ITEM_GAP,
  LABEL_HEIGHT,
  layoutThumbs,
  MAX_THUMB_HEIGHT,
  scrollToShow,
  THUMB_WIDTH,
  thumbSize,
  visibleThumbs,
} from "@/features/thumbnails/layout";
import { Thumbnails, type PageEditing, type SavePages } from "@/features/thumbnails/Thumbnails";
import type { PageRenderer } from "@/features/viewer/renderer";
import { strings } from "@/i18n";

const LETTER = { widthPt: 612, heightPt: 792 };
const LANDSCAPE = { widthPt: 842, heightPt: 595 };
const STRIP = { widthPt: 100, heightPt: 2000 };

describe("thumbnail layout", () => {
  it("gives every thumbnail one width and the page's shape, within a height", () => {
    expect(thumbSize(LETTER)).toEqual({ width: THUMB_WIDTH, height: (THUMB_WIDTH * 792) / 612 });
    expect(thumbSize(LANDSCAPE).width).toBe(THUMB_WIDTH);
    expect(thumbSize(STRIP)).toEqual({ width: (MAX_THUMB_HEIGHT * 100) / 2000, height: MAX_THUMB_HEIGHT });
  });

  it("stacks thumbnails with their labels and finds the ones in view", () => {
    const layout = layoutThumbs(Array(100).fill(LETTER));
    const pitch = thumbSize(LETTER).height + LABEL_HEIGHT + ITEM_GAP;
    expect(layout.boxes[1]!.top - layout.boxes[0]!.top).toBeCloseTo(pitch);
    // Items 10 to 12 are in view; three more are kept on either side.
    const range = visibleThumbs(layout, layout.boxes[10]!.top, pitch * 2.5);
    expect(range).toEqual({ first: 7, last: 15 });
    expect(visibleThumbs(layoutThumbs([]), 0, 500)).toEqual({ first: 0, last: -1 });
  });

  it("scrolls as little as needed to show a thumbnail", () => {
    const layout = layoutThumbs(Array(100).fill(LETTER));
    const height = 600;
    expect(scrollToShow(layout, 0, 0, height)).toBe(0);
    const below = scrollToShow(layout, 20, 0, height);
    expect(below + height).toBeGreaterThanOrEqual(layout.boxes[20]!.top + layout.boxes[20]!.height);
    expect(scrollToShow(layout, 2, below, height)).toBe(layout.boxes[2]!.top - ITEM_GAP);
  });
});

describe("Thumbnails", () => {
  beforeEach(() => {
    // jsdom has no canvas.
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  });

  function setup(currentPage = 1) {
    const renderer = {
      render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
    } satisfies PageRenderer;
    const onJumpToPage = vi.fn();
    const pages = Array(50).fill(LETTER);
    const utils = render(
      <div style={{ height: 600 }}>
        <Thumbnails
          pages={pages}
          doc={3}
          renderer={renderer}
          currentPage={currentPage}
          onJumpToPage={onJumpToPage}
          requestDelayMs={0}
        />
      </div>,
    );
    const list = screen.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
    return { ...utils, renderer, onJumpToPage, list, pages, user: userEvent.setup() };
  }

  it("shows only the thumbnails near the view and renders them small and unturned", () => {
    const { renderer } = setup();
    const shown = screen.getAllByRole("option").map((option) => option.getAttribute("aria-label"));
    expect(shown[0]).toBe(strings.canvas.page(1));
    expect(shown.length).toBeLessThan(15);
    const args = renderer.render.mock.calls.map(([call]) => call);
    expect(args.every((call) => call.rotation === "none" && call.doc === 3 && call.scale < 1)).toBe(true);
    expect(args.map((call) => call.pageIndex)).toEqual(shown.map((_, index) => index));
  });

  it("goes to a page, marks the page being read and keeps it in view", async () => {
    const { user, onJumpToPage, rerender, list, renderer, pages } = setup();
    await user.click(screen.getByRole("option", { name: strings.canvas.page(2) }));
    expect(onJumpToPage).toHaveBeenCalledWith(2);
    expect(screen.getByRole("option", { name: strings.canvas.page(1) })).toHaveAttribute("aria-current", "page");

    rerender(
      <div style={{ height: 600 }}>
        <Thumbnails pages={pages} doc={3} renderer={renderer} currentPage={40} onJumpToPage={onJumpToPage} requestDelayMs={0} />
      </div>,
    );
    const scroller = list.parentElement!;
    expect(scroller.scrollTop).toBeGreaterThan(0);
    act(() => scroller.dispatchEvent(new Event("scroll")));
    expect(screen.getByRole("option", { name: strings.canvas.page(40) })).toHaveAttribute("aria-current", "page");
  });

  it("moves between thumbnails with the arrow keys", async () => {
    setup();
    const first = screen.getByRole("option", { name: strings.canvas.page(1) });
    first.focus();
    fireEvent.keyDown(first, { key: "ArrowDown" });
    await act(async () => {});
    expect(screen.getByRole("option", { name: strings.canvas.page(2) })).toHaveFocus();
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    await act(async () => {});
    expect(first).toHaveFocus();
  });

  it("never renders a sensitive document's pages small, and still goes to them (B3-10)", async () => {
    const { user, onJumpToPage, rerender, list, renderer, pages } = setup();
    const cancels = renderer.render.mock.results.map((result) => result.value.cancel);
    expect(cancels.length).toBeGreaterThan(0);
    expect(list.querySelectorAll("canvas").length).toBe(cancels.length);
    renderer.render.mockClear();

    // Marked while open: what was drawn goes, the renders on their way stop, and none follows.
    rerender(
      <div style={{ height: 600 }}>
        <Thumbnails pages={pages} doc={4} renderer={renderer} currentPage={1} onJumpToPage={onJumpToPage} requestDelayMs={0} sensitive />
      </div>,
    );
    expect(renderer.render).not.toHaveBeenCalled();
    expect(cancels.every((cancel) => cancel.mock.calls.length > 0)).toBe(true);
    expect(list.querySelector("canvas")).toBeNull();
    expect(screen.getByRole("note")).toHaveTextContent(strings.sidebar.thumbnailsSensitive);

    // Every page is still there to go to.
    expect(screen.getAllByRole("option").length).toBe(cancels.length);
    await user.click(screen.getByRole("option", { name: strings.canvas.page(3) }));
    expect(onJumpToPage).toHaveBeenCalledWith(3);
    const scroller = list.parentElement!;
    scroller.scrollTop = 2000;
    act(() => scroller.dispatchEvent(new Event("scroll")));
    expect(renderer.render).not.toHaveBeenCalled();
  });
});

describe("page management in the thumbnails (B2-05)", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  });

  function setup({
    allowed = true,
    count = 10,
    savePages,
    insertFrom,
    insertFromScanner,
  }: {
    allowed?: boolean;
    count?: number;
    savePages?: SavePages;
    insertFrom?: PageEditing["insertFrom"];
    insertFromScanner?: PageEditing["insertFromScanner"];
  } = {}) {
    const apply = vi.fn<PageEditing["apply"]>(() => Promise.resolve());
    const onJumpToPage = vi.fn();
    const pages = Array(count).fill(LETTER);
    render(
      <div style={{ height: 600 }}>
        <Thumbnails
          pages={pages}
          doc={3}
          currentPage={1}
          onJumpToPage={onJumpToPage}
          editing={{ allowed, apply, insertFrom, insertFromScanner }}
          savePages={savePages}
          requestDelayMs={0}
        />
      </div>,
    );
    const thumb = (number: number) => screen.getByRole("option", { name: strings.canvas.page(number) });
    const selected = () =>
      screen
        .getAllByRole("option")
        .filter((option) => option.getAttribute("aria-selected") === "true")
        .map((option) => option.getAttribute("aria-label"));
    const menu = async (number: number, item: string) => {
      fireEvent.contextMenu(thumb(number));
      return screen.findByRole("menuitem", { name: new RegExp(`^${item}`) });
    };
    return { apply, onJumpToPage, thumb, selected, menu, user: userEvent.setup() };
  }

  it("selects with a click, Ctrl and Shift, and says how many", async () => {
    const { user, thumb, selected, onJumpToPage } = setup();
    await user.click(thumb(2));
    expect(onJumpToPage).toHaveBeenCalledWith(2);
    await user.keyboard("{Control>}");
    await user.click(thumb(4));
    await user.keyboard("{/Control}{Shift>}");
    await user.click(thumb(6));
    await user.keyboard("{/Shift}");
    expect(selected()).toEqual([4, 5, 6].map((n) => strings.canvas.page(n)));
    expect(screen.getByText(strings.pages.selected(3))).toBeInTheDocument();
    // Only a plain click goes to a page.
    expect(onJumpToPage).toHaveBeenCalledTimes(1);
  });

  it("turns, inserts and deletes the selected pages from the context menu", async () => {
    const { user, apply, menu } = setup();
    await user.click(await menu(3, strings.pages.rotateCw));
    expect(apply).toHaveBeenLastCalledWith({ kind: "rotatePages", pages: [2], by: "cw90" });
    await user.click(await menu(3, strings.pages.rotateCcw));
    expect(apply).toHaveBeenLastCalledWith({ kind: "rotatePages", pages: [2], by: "cw270" });
    await user.click(await menu(3, strings.pages.insertBefore));
    expect(apply).toHaveBeenLastCalledWith({ kind: "insertBlankPage", at: 2, like: 2 });
    await user.click(await menu(5, strings.pages.insertAfter));
    expect(apply).toHaveBeenLastCalledWith({ kind: "insertBlankPage", at: 5, like: 4 });
    await user.click(await menu(5, strings.pages.delete));
    expect(apply).toHaveBeenLastCalledWith({ kind: "deletePages", pages: [4] });
  });

  it("takes the pages of another file in before or after the selected page, and selects them (B2-06)", async () => {
    const insertFrom = vi.fn<NonNullable<PageEditing["insertFrom"]>>(() => Promise.resolve(3));
    const { user, selected, menu } = setup({ insertFrom });
    await user.click(await menu(4, strings.pages.insertFileBefore));
    expect(insertFrom).toHaveBeenLastCalledWith(3);
    // The pages that came in are page 4 and the two after it.
    await waitFor(() => expect(selected()).toEqual([4, 5, 6].map((n) => strings.canvas.page(n))));
    // After the page that was pressed (not one of the selected): the place after page 2.
    await user.click(await menu(2, strings.pages.insertFileAfter));
    expect(insertFrom).toHaveBeenLastCalledWith(2);
  });

  it("does nothing when the user closes the dialog, and says why when the file cannot be used (B2-06)", async () => {
    const insertFrom = vi.fn<NonNullable<PageEditing["insertFrom"]>>(() => Promise.resolve(null));
    const { user, selected, menu } = setup({ insertFrom });
    await user.click(await menu(2, strings.pages.insertFileAfter));
    expect(insertFrom).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("alert")).toBeNull();
    // The selection is the page that was pressed, as for any menu.
    expect(selected()).toEqual([strings.canvas.page(2)]);

    const failures = [
      [{ code: "notAllowed", message: "" }, strings.pages.sourceNotAllowed],
      [{ code: "limitExceeded", message: "" }, strings.pages.sourceTooLarge],
      [{ code: "tooLarge", message: "" }, strings.pages.sourceTooLarge],
      [{ code: "corrupted", message: "" }, strings.pages.sourceFailed],
      [{ code: "notPdf", message: "" }, strings.pages.sourceFailed],
    ] as const;
    for (const [error, text] of failures) {
      insertFrom.mockRejectedValueOnce(error);
      await user.click(await menu(2, strings.pages.insertFileBefore));
      expect(await screen.findByRole("alert")).toHaveTextContent(text);
    }
  });

  it("offers the pages of another file only where it can be asked for, and not against the author (B2-06)", async () => {
    const without = setup();
    fireEvent.contextMenu(without.thumb(2));
    await screen.findByRole("menuitem", { name: new RegExp(`^${strings.pages.rotateCw}`) });
    expect(screen.queryByRole("menuitem", { name: new RegExp(strings.pages.insertFileBefore) })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: new RegExp(strings.pages.insertFromScanner) })).toBeNull();
  });

  it("inserts pages from a scanner after the selected page, selects them, and respects author permissions (B7-07)", async () => {
    const insertFromScanner = vi.fn<NonNullable<PageEditing["insertFromScanner"]>>(() => Promise.resolve(2));
    const { user, selected, menu, thumb } = setup({ insertFromScanner });
    // Single selected page: inserts after page 3 (0-based index 3).
    await user.click(await menu(3, strings.pages.insertFromScanner));
    expect(insertFromScanner).toHaveBeenLastCalledWith(3);
    await waitFor(() => expect(selected()).toEqual([4, 5].map((n) => strings.canvas.page(n))));

    // Multi-selection: inserts after the last selected page (pages 2 and 5 -> index 5).
    await user.click(thumb(2));
    await user.keyboard("{Control>}");
    await user.click(thumb(5));
    await user.keyboard("{/Control}");
    await user.click(await menu(5, strings.pages.insertFromScanner));
    expect(insertFromScanner).toHaveBeenLastCalledWith(5);

    // Cancelled scan (resolves null): no alert shown.
    insertFromScanner.mockResolvedValueOnce(null);
    await user.click(await menu(2, strings.pages.insertFromScanner));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("disables inserting from a scanner when the author forbids assembling or modifying pages (B7-07)", async () => {
    const insertFromScanner = vi.fn<NonNullable<PageEditing["insertFromScanner"]>>(() => Promise.resolve(1));
    const { user, menu } = setup({ allowed: false, insertFromScanner });
    const item = await menu(2, strings.pages.insertFromScanner);
    expect(item).toHaveAttribute("aria-disabled", "true");
    await user.click(item);
    expect(insertFromScanner).not.toHaveBeenCalled();
  });

  it("saves the selected pages as a file of their own from the context menu, when that is offered (B2-06)", async () => {
    const open = vi.fn<SavePages["open"]>();
    const { user, thumb, menu } = setup({ savePages: { allowed: true, open } });
    await user.click(thumb(2));
    await user.keyboard("{Control>}");
    await user.click(thumb(4));
    await user.keyboard("{/Control}");
    await user.click(await menu(4, strings.pages.saveSelected));
    expect(open).toHaveBeenCalledWith([1, 3]);
  });

  it("does not offer saving pages without the option, and disables it when the author forbids copying", async () => {
    const without = setup();
    fireEvent.contextMenu(without.thumb(2));
    await screen.findByRole("menuitem", { name: new RegExp(`^${strings.pages.rotateCw}`) });
    expect(screen.queryByRole("menuitem", { name: new RegExp(strings.pages.saveSelected) })).toBeNull();
  });

  it("disables saving pages, and says why, when the author forbids copying (MVP-19)", async () => {
    const open = vi.fn<SavePages["open"]>();
    const { user, thumb, menu } = setup({ savePages: { allowed: false, open } });
    await user.click(thumb(2));
    const item = await menu(2, strings.pages.saveSelected);
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.click(item);
    expect(open).not.toHaveBeenCalled();
  });

  it("deletes with the Delete key, but never every page", async () => {
    const { user, apply, thumb } = setup({ count: 3 });
    await user.click(thumb(2));
    await user.keyboard("{Delete}");
    expect(apply).toHaveBeenLastCalledWith({ kind: "deletePages", pages: [1] });
    apply.mockClear();
    await user.keyboard("{Control>}a{/Control}{Delete}");
    expect(apply).not.toHaveBeenCalled();
    expect(await screen.findByRole("alert")).toHaveTextContent(strings.pages.keepOne);
  });

  it("deletes the page with the focus when none is selected", async () => {
    const { apply, thumb } = setup();
    thumb(1).focus();
    fireEvent.keyDown(thumb(1), { key: "ArrowDown" });
    await act(async () => {});
    expect(thumb(2)).toHaveFocus();
    fireEvent.keyDown(thumb(2), { key: "Delete" });
    expect(apply).toHaveBeenLastCalledWith({ kind: "deletePages", pages: [1] });
  });

  it("moves the selected pages to a page number from the keyboard", async () => {
    const { user, apply, menu } = setup();
    await user.click(await menu(5, strings.pages.moveTo));
    const dialog = await screen.findByRole("dialog", { name: strings.pages.move.title });
    const number = within(dialog).getByLabelText(strings.pages.move.page);
    await user.clear(number);
    await user.type(number, "11");
    await user.click(within(dialog).getByRole("button", { name: strings.pages.move.confirm }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent(strings.pages.move.outOfRange(10));
    await user.clear(number);
    await user.type(number, "1");
    await user.click(within(dialog).getByRole("button", { name: strings.pages.move.confirm }));
    expect(apply).toHaveBeenLastCalledWith({ kind: "movePages", pages: [4], before: 0 });
  });

  it("drags the selected pages to another place", () => {
    const { apply, thumb } = setup();
    const list = screen.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
    // In jsdom every element is at 0, 0: list coordinates are the pointer's.
    fireEvent.pointerDown(thumb(5), { pointerId: 1, button: 0, clientX: 60, clientY: 800 });
    fireEvent.pointerMove(list, { pointerId: 1, clientX: 60, clientY: 10 });
    fireEvent.pointerUp(list, { pointerId: 1, clientX: 60, clientY: 10 });
    expect(apply).toHaveBeenLastCalledWith({ kind: "movePages", pages: [4], before: 0 });
  });

  it("asks to save first when there are too many unsaved changes to keep (B2-13)", async () => {
    const { user, apply, thumb } = setup();
    apply.mockRejectedValueOnce({ code: "limitExceeded", message: "" });
    await user.click(thumb(2));
    await user.keyboard("{Delete}");
    expect(await screen.findByRole("alert")).toHaveTextContent(strings.pages.saveFirst);
    apply.mockRejectedValueOnce({ code: "internal", message: "" });
    await user.keyboard("{Delete}");
    expect(await screen.findByText(strings.pages.failed)).toBeInTheDocument();
  });

  it("offers nothing that changes pages when the author forbids it", async () => {
    const { user, apply, menu, thumb } = setup({ allowed: false });
    expect(await menu(2, strings.pages.delete)).toHaveAttribute("aria-disabled", "true");
    expect(screen.getByText(strings.pages.notAllowed)).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(thumb(2));
    await user.keyboard("{Delete}");
    expect(apply).not.toHaveBeenCalled();
  });
});

describe("hidden thumbnails (#513)", () => {
  beforeEach(() => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
  });

  it("keeps scroll position and sends no renders for first pages when hidden and restored", () => {
    let resizeCallback: (() => void) | null = null;
    vi.stubGlobal(
      "ResizeObserver",
      vi.fn(function (callback: () => void) {
        resizeCallback = callback;
        return {
          observe: vi.fn(),
          unobserve: vi.fn(),
          disconnect: vi.fn(() => {
            resizeCallback = null;
          }),
        };
      }),
    );
    let clientHeight = 600;
    const heightSpy = vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(() => clientHeight);
    try {
      const renderer = {
        render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
      } satisfies PageRenderer;
      const onJumpToPage = vi.fn();
      const pages = Array(1000).fill(LETTER);
      const { rerender } = render(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={300}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={true}
          />
        </div>,
      );
      const list = screen.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
      const scroller = list.parentElement!;
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      const initialScrollTop = scroller.scrollTop;
      expect(initialScrollTop).toBeGreaterThan(0);
      expect(screen.getByRole("option", { name: strings.canvas.page(300) })).toBeInTheDocument();
      renderer.render.mockClear();

      // Hide tab: shown becomes false, dimensions and scrollTop become 0
      clientHeight = 0;
      scroller.scrollTop = 0;
      rerender(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={300}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={false}
          />
        </div>,
      );
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      // While hidden: no new render requests, especially not for the first pages
      expect(renderer.render.mock.calls.some(([arg]) => arg.pageIndex === 0)).toBe(false);
      expect(renderer.render).not.toHaveBeenCalled();

      // Switch back: restore dimensions and shown becomes true
      clientHeight = 600;
      rerender(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={300}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={true}
          />
        </div>,
      );
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      // Scroll position is preserved, still rendering around page 300
      expect(scroller.scrollTop).toBe(initialScrollTop);
      expect(screen.getByRole("option", { name: strings.canvas.page(300) })).toBeInTheDocument();
      expect(screen.queryByRole("option", { name: strings.canvas.page(1) })).toBeNull();
    } finally {
      heightSpy.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("handles hiding in the same commit where parent layout effect zeros dimensions", () => {
    let resizeCallback: (() => void) | null = null;
    vi.stubGlobal(
      "ResizeObserver",
      vi.fn(function (callback: () => void) {
        resizeCallback = callback;
        return {
          observe: vi.fn(),
          unobserve: vi.fn(),
          disconnect: vi.fn(() => {
            resizeCallback = null;
          }),
        };
      }),
    );
    let clientHeight = 600;
    const heightSpy = vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(() => clientHeight);
    try {
      const renderer = {
        render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
      } satisfies PageRenderer;
      const onJumpToPage = vi.fn();
      const pages = Array(1000).fill(LETTER);

      function Harness({ shown }: { shown: boolean }) {
        const containerRef = useRef<HTMLDivElement>(null);
        useLayoutEffect(() => {
          if (!shown) {
            const scroller = containerRef.current?.querySelector('[role="listbox"]')?.parentElement;
            if (scroller) {
              clientHeight = 0;
              scroller.scrollTop = 0;
              resizeCallback?.();
            }
          }
        }, [shown]);

        return (
          <div ref={containerRef} style={{ height: 600 }}>
            <Thumbnails
              pages={pages}
              doc={3}
              renderer={renderer}
              currentPage={300}
              onJumpToPage={onJumpToPage}
              requestDelayMs={0}
              shown={shown}
            />
          </div>
        );
      }

      const { rerender } = render(<Harness shown={true} />);
      const list = screen.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
      const scroller = list.parentElement!;
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      const initialScrollTop = scroller.scrollTop;
      expect(initialScrollTop).toBeGreaterThan(0);
      expect(screen.getByRole("option", { name: strings.canvas.page(300) })).toBeInTheDocument();
      renderer.render.mockClear();

      // Hide tab: shown becomes false. Harness useLayoutEffect zeros dimensions and triggers resizeCallback
      // in the same commit before any useEffect runs.
      rerender(<Harness shown={false} />);

      // While hidden: no render requests for the first pages
      expect(renderer.render.mock.calls.some(([arg]) => arg.pageIndex === 0)).toBe(false);
      expect(renderer.render).not.toHaveBeenCalled();

      // Switch back: restore dimensions
      clientHeight = 600;
      rerender(<Harness shown={true} />);
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      expect(scroller.scrollTop).toBe(initialScrollTop);
      expect(screen.getByRole("option", { name: strings.canvas.page(300) })).toBeInTheDocument();
      expect(screen.queryByRole("option", { name: strings.canvas.page(1) })).toBeNull();
    } finally {
      heightSpy.mockRestore();
      vi.unstubAllGlobals();
    }
  });

  it("scrolls to the new current page when restored if current page changed while hidden", () => {
    let resizeCallback: (() => void) | null = null;
    vi.stubGlobal(
      "ResizeObserver",
      vi.fn(function (callback: () => void) {
        resizeCallback = callback;
        return {
          observe: vi.fn(),
          unobserve: vi.fn(),
          disconnect: vi.fn(() => {
            resizeCallback = null;
          }),
        };
      }),
    );
    try {
      const renderer = {
        render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
      } satisfies PageRenderer;
      const onJumpToPage = vi.fn();
      const pages = Array(1000).fill(LETTER);
      const { rerender } = render(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={300}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={true}
          />
        </div>,
      );
      const list = screen.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
      const scroller = list.parentElement!;
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 600 });
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });
      const initialScrollTop = scroller.scrollTop;
      expect(initialScrollTop).toBeGreaterThan(0);

      // Hide tab
      rerender(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={300}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={false}
          />
        </div>,
      );
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
      scroller.scrollTop = 0;
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      // Change current page to 500 while hidden
      rerender(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={500}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={false}
          />
        </div>,
      );
      // While hidden, scrollTop should not be changed by scrollToShow
      expect(scroller.scrollTop).toBe(0);

      // Restore tab
      Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 600 });
      rerender(
        <div style={{ height: 600 }}>
          <Thumbnails
            pages={pages}
            doc={3}
            renderer={renderer}
            currentPage={500}
            onJumpToPage={onJumpToPage}
            requestDelayMs={0}
            shown={true}
          />
        </div>,
      );
      act(() => {
        resizeCallback?.();
        scroller.dispatchEvent(new Event("scroll"));
      });

      // Restored and scrolled to page 500
      expect(scroller.scrollTop).toBeGreaterThan(initialScrollTop);
      expect(screen.getByRole("option", { name: strings.canvas.page(500) })).toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("displays document page labels alongside physical page numbers when present", () => {
    const renderer = {
      render: vi.fn<PageRenderer["render"]>(() => ({ result: new Promise(() => {}), cancel: vi.fn() })),
    } satisfies PageRenderer;
    const onJumpToPage = vi.fn();
    const pages = Array(10).fill(LETTER);
    const pageLabels = ["i", "ii", "iii", "iv", "1", "2", "3", "4", "A-1", "A-2"];
    render(
      <div style={{ height: 600 }}>
        <Thumbnails
          pages={pages}
          pageLabels={pageLabels}
          doc={3}
          renderer={renderer}
          currentPage={1}
          onJumpToPage={onJumpToPage}
          requestDelayMs={0}
        />
      </div>,
    );
    const options = screen.getAllByRole("option");
    expect(options[0]?.getAttribute("aria-label")).toBe(strings.canvas.pageWithLabel("i", 1, 10));
    expect(options[0]?.textContent).toContain(strings.pages.thumbnailLabel("i", 1, 10));

    expect(options[3]?.getAttribute("aria-label")).toBe(strings.canvas.pageWithLabel("iv", 4, 10));
    expect(options[3]?.textContent).toContain(strings.pages.thumbnailLabel("iv", 4, 10));

    // Page 5 label is "1" (different from physical 5)
    expect(options[4]?.getAttribute("aria-label")).toBe(strings.canvas.pageWithLabel("1", 5, 10));
    expect(options[4]?.textContent).toContain(strings.pages.thumbnailLabel("1", 5, 10));
  });
});
