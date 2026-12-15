import { act, fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createRef, useLayoutEffect, useRef, type Ref } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { PageSize, Rotation, Zoom } from "@/features/shell/model";
import { DocumentView, type DocumentViewHandle } from "@/features/viewer/DocumentView";
import type { LinkSource } from "@/features/links/source";
import { createAnnotationSource, type AnnotationSource } from "@/features/annotations/source";
import type { Tool } from "@/features/annotations/tools";
import { createTextSource, type TextSource } from "@/features/text/source";
import type { Highlights } from "@/features/viewer/highlights";
import {
  CSS_PX_PER_PT,
  PAGE_GAP_PX,
  PAGE_PADDING_PX,
  contentWidth,
  layoutPages,
  pageLeft,
  pageToBox,
  rowEndScrollTop,
  singleRowLayout,
  type PageLayoutMode,
} from "@/features/viewer/layout";
import type { PageRenderer, RenderJob } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type { Edit, IpcError, PageAnnotation, PageLink, PageText, RenderPageArgs, TextLine } from "@/ipc/generated/contract";
import type { RasterImage } from "@/ipc/raster";

const LETTER = { widthPt: 612, heightPt: 792 };
const PITCH = 792 * CSS_PX_PER_PT + PAGE_GAP_PX; // one Letter page at 100% plus the gap

type Call = {
  args: Omit<RenderPageArgs, "request">;
  resolve: (raster: RasterImage) => void;
  reject: (error: IpcError) => void;
  cancel: ReturnType<typeof vi.fn>;
};

/** Records every render request; the test settles them. */
function fakeRenderer() {
  const calls: Call[] = [];
  const renderer: PageRenderer = {
    render(args) {
      let resolve: Call["resolve"] = () => {};
      let reject: Call["reject"] = () => {};
      const result = new Promise<RasterImage>((ok, fail) => {
        resolve = ok;
        reject = fail;
      });
      const cancel = vi.fn(() => reject({ code: "cancelled", message: "" }));
      calls.push({ args, resolve, reject, cancel });
      return { result, cancel } satisfies RenderJob;
    },
  };
  const active = () => calls.filter((call) => call.cancel.mock.calls.length === 0);
  return { renderer, calls, active };
}

const raster = (): RasterImage => ({ width: 2, height: 2, pixels: new Uint8ClampedArray(16) });

type HarnessProps = {
  pages: PageSize[];
  zoom?: Zoom;
  rotation?: Rotation;
  layoutMode?: PageLayoutMode;
  continuous?: boolean;
  renderer?: PageRenderer;
  onPage?: (page: number) => void;
  onZoomStep?: (direction: 1 | -1) => void;
  highlights?: Highlights;
  links?: LinkSource;
  onLinkHover?: (text: string | null) => void;
  onLinkActivate?: (link: PageLink) => void;
  text?: TextSource;
  onSelectionChange?: (selected: boolean) => void;
  onNoText?: () => void;
  onRecognised?: (pageIndex: number, recognised: boolean) => void;
  annotations?: AnnotationSource;
  onAnnotationEdit?: (edit: Edit) => void;
  tool?: Tool;
  view?: Ref<DocumentViewHandle>;
  active?: boolean;
  onLayoutHide?: (scroller: HTMLElement) => void;
};

function Harness({
  pages,
  zoom = 100,
  rotation = 0,
  layoutMode,
  continuous,
  renderer,
  onPage,
  onZoomStep,
  highlights,
  links,
  onLinkHover,
  onLinkActivate,
  text,
  onSelectionChange,
  onNoText,
  onRecognised,
  annotations,
  onAnnotationEdit,
  tool,
  view,
  active = true,
  onLayoutHide,
}: HarnessProps) {
  const scroller = useRef<HTMLElement>(null);
  const wasActive = useRef(active);
  useLayoutEffect(() => {
    if (wasActive.current && !active && scroller.current) {
      onLayoutHide?.(scroller.current);
    }
    wasActive.current = active;
  }, [active, onLayoutHide]);
  return (
    <main ref={scroller} data-testid="scroller" style={{ overflow: "auto" }}>
      <DocumentView
        ref={view}
        pages={pages}
        zoom={zoom}
        rotation={rotation}
        layoutMode={layoutMode}
        continuous={continuous}
        scrollContainer={scroller}
        active={active}
        doc={7}
        renderer={renderer}
        onCurrentPageChange={onPage}
        onZoomStep={onZoomStep}
        highlights={highlights}
        links={links}
        onLinkHover={onLinkHover}
        onLinkActivate={onLinkActivate}
        text={text}
        onSelectionChange={onSelectionChange}
        onNoText={onNoText}
        onRecognised={onRecognised}
        annotations={annotations}
        onAnnotationEdit={onAnnotationEdit}
        tool={tool}
        requestDelayMs={0}
      />
    </main>
  );
}

/** jsdom has no layout: give the scroller a size, and scroll it. */
function sizeScroller(height: number, width = 1000) {
  const element = screen.getByTestId("scroller");
  Object.defineProperty(element, "clientHeight", { configurable: true, value: height });
  Object.defineProperty(element, "clientWidth", { configurable: true, value: width });
  return element;
}

function scrollTo(element: HTMLElement, top: number) {
  act(() => {
    element.scrollTop = top;
    element.dispatchEvent(new Event("scroll"));
  });
}

const mountedPages = () =>
  screen.getAllByRole("img").map((page) => Number(page.getAttribute("aria-label")!.match(/\d+/)![0]));

let putImageData: ReturnType<typeof vi.fn>;

beforeEach(() => {
  // jsdom implements neither 2D canvas nor ImageData.
  putImageData = vi.fn();
  vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue({
    putImageData,
  } as unknown as CanvasRenderingContext2D);
  vi.stubGlobal(
    "ImageData",
    class {
      data: Uint8ClampedArray;
      width: number;
      height: number;
      constructor(data: Uint8ClampedArray, width: number, height: number) {
        this.data = data;
        this.width = width;
        this.height = height;
      }
    },
  );
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("DocumentView", () => {
  it("mounts and renders only the pages near the viewport", () => {
    const { renderer, calls } = fakeRenderer();
    const { rerender } = render(<Harness pages={Array(1000).fill(LETTER)} renderer={renderer} />);
    sizeScroller(800);
    rerender(<Harness pages={Array(1000).fill(LETTER)} renderer={renderer} />);
    scrollTo(screen.getByTestId("scroller"), 0);

    expect(mountedPages()).toEqual([1, 2, 3]);
    expect(calls.map((call) => call.args.pageIndex)).toEqual([0, 1, 2]);
    expect(calls[0]!.args).toEqual({ doc: 7, pageIndex: 0, scale: 1.333, rotation: "none" });
    // The scroll content still has the height of all 1000 pages.
    const content = screen.getByTestId("scroller").firstElementChild as HTMLElement;
    expect(parseFloat(content.style.height)).toBeGreaterThan(PITCH * 999);
  });

  it("content that fits fills the viewport's width; wider content scrolls sideways (#83)", () => {
    const { rerender } = render(<Harness pages={[LETTER]} zoom="fitWidth" />);
    const scroller = sizeScroller(800, 905);
    act(() => scroller.dispatchEvent(new Event("scroll")));
    const content = () => scroller.firstElementChild as HTMLElement;
    // Not 905px: the viewport may really be 904.67 pixels wide.
    expect(content().style.width).toBe("100%");

    rerender(<Harness pages={[LETTER]} zoom={400} />);
    expect(content().style.width).toBe(`${612 * CSS_PX_PER_PT * 4 + 2 * PAGE_PADDING_PX}px`);
  });

  it("cancels pages that scroll out of range and requests the new ones", () => {
    const { renderer, calls, active } = fakeRenderer();
    render(<Harness pages={Array(100).fill(LETTER)} renderer={renderer} />);
    const scroller = sizeScroller(800);
    scrollTo(scroller, 0);
    const first = calls.slice(0, 3);

    // Page 51 (index 50) fills the viewport; two pages on each side stay mounted.
    scrollTo(scroller, PAGE_PADDING_PX + PITCH * 50);
    expect(mountedPages()).toEqual([49, 50, 51, 52, 53]);
    for (const call of first) expect(call.cancel).toHaveBeenCalled();
    expect(active().map((call) => call.args.pageIndex).sort((a, b) => a - b)).toEqual([48, 49, 50, 51, 52]);
  });

  it("in two-page mode, mounts only the visible rows plus overscan rows", () => {
    const { renderer, calls } = fakeRenderer();
    render(<Harness pages={Array(100).fill(LETTER)} layoutMode="twoPage" renderer={renderer} />);
    const scroller = sizeScroller(800);
    scrollTo(screen.getByTestId("scroller"), 0);

    // Row 0 is visible; rows 1 and 2 stay mounted as overscan.
    // Rows 0, 1, 2 comprise pages 1 through 6.
    expect(mountedPages()).toEqual([1, 2, 3, 4, 5, 6]);
    expect(calls.map((call) => call.args.pageIndex)).toEqual([0, 1, 2, 3, 4, 5]);

    // Scroll down to row 10 (pages 21 and 22).
    // In twoPage layout, rows 8, 9, 10, 11, 12 stay mounted (5 rows = 10 pages).
    scrollTo(scroller, PAGE_PADDING_PX + PITCH * 10);
    expect(mountedPages()).toEqual([17, 18, 19, 20, 21, 22, 23, 24, 25, 26]);
  });

  it("draws rendered pages at their native resolution", async () => {
    const { renderer, calls } = fakeRenderer();
    render(<Harness pages={[LETTER]} renderer={renderer} />);
    await act(async () => calls[0]!.resolve(raster()));

    const page = screen.getByRole("img", { name: "第 1 頁" });
    expect(page).toHaveAttribute("data-state", "ready");
    const canvas = page.querySelector("canvas")!;
    expect([canvas.width, canvas.height]).toEqual([2, 2]);
    expect(putImageData).toHaveBeenCalledTimes(1);
  });

  it("releases canvas surfaces and cancels in-flight jobs when unmounted (tab closed)", async () => {
    const { renderer, calls } = fakeRenderer();
    const { unmount, container } = render(<Harness pages={[LETTER, LETTER]} renderer={renderer} />);
    // Page 0 resolves and draws; page 1 remains in-flight.
    await act(async () => {
      calls[0]!.resolve(raster());
    });
    const canvas = container.querySelector("canvas")!;
    expect([canvas.width, canvas.height]).toEqual([2, 2]);
    expect(calls[1]!.cancel).not.toHaveBeenCalled();

    unmount();

    expect(canvas.width).toBe(0);
    expect(canvas.height).toBe(0);
    expect(calls[1]!.cancel).toHaveBeenCalled();
  });

  it("releases both whole-page and detail canvases when unmounted while zoomed in", async () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls } = fakeRenderer();
      const pages: PageSize[] = Array(3).fill(LETTER);
      const { unmount, rerender } = render(<Harness pages={pages} renderer={renderer} />);
      const element = sizeScroller(900);
      scrollTo(element, 0);
      await act(async () => calls.forEach((call) => call.resolve(raster())));
      const before = calls.length;
      const page = screen.getByRole("img", { name: strings.canvas.page(1) });
      expect(page.hasAttribute("data-sharp")).toBe(true);

      // 400%: a page is 3264 x 4224 pixels, many times the 1000 x 900 on screen.
      rerender(<Harness pages={pages} renderer={renderer} zoom={400} />);
      act(() => element.dispatchEvent(new Event("scroll")));
      act(() => vi.advanceTimersByTime(150)); // RESCALE_DELAY_MS

      const asked = calls.slice(before);
      expect(asked.length).toBeGreaterThanOrEqual(1);
      const part = asked[0]!.args.region!;
      const pixels = new Uint8ClampedArray(part.width * part.height * 4);
      await act(async () => asked[0]!.resolve({ width: part.width, height: part.height, pixels }));

      const canvas = page.querySelector<HTMLCanvasElement>("canvas:not([data-detail])")!;
      const detailCanvas = page.querySelector<HTMLCanvasElement>("canvas[data-detail]")!;
      expect(canvas.width).toBeGreaterThan(0);
      expect(detailCanvas.width).toBeGreaterThan(0);

      unmount();

      expect(canvas.width).toBe(0);
      expect(canvas.height).toBe(0);
      expect(detailCanvas.width).toBe(0);
      expect(detailCanvas.height).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("releases the replacement canvas surface on unmount after a retry", async () => {
    const { renderer, calls } = fakeRenderer();
    const user = userEvent.setup();
    const { unmount, container } = render(<Harness pages={[LETTER]} renderer={renderer} />);
    await act(async () => {
      calls[0]!.reject({ code: "workerCrashed", message: "" });
    });

    const failed = screen.getByRole("img", { name: "第 1 頁" });
    expect(failed).toHaveTextContent(strings.canvas.pageRenderFailed);

    await user.click(screen.getByRole("button", { name: strings.error.retry }));
    expect(calls).toHaveLength(2);
    await act(async () => calls[1]!.resolve(raster()));

    const retryCanvas = container.querySelector("canvas")!;
    expect([retryCanvas.width, retryCanvas.height]).toEqual([2, 2]);

    unmount();

    expect(retryCanvas.width).toBe(0);
    expect(retryCanvas.height).toBe(0);
  });

  it("shows a failed page with a retry button, without affecting the others", async () => {
    const { renderer, calls } = fakeRenderer();
    const user = userEvent.setup();
    render(<Harness pages={[LETTER, LETTER]} renderer={renderer} />);
    await act(async () => {
      calls[0]!.reject({ code: "workerCrashed", message: "" });
      calls[1]!.resolve(raster());
    });

    const failed = screen.getByRole("img", { name: "第 1 頁" });
    expect(failed).toHaveTextContent(strings.canvas.pageRenderFailed);
    expect(screen.getByRole("img", { name: "第 2 頁" })).toHaveAttribute("data-state", "ready");

    await user.click(screen.getByRole("button", { name: strings.error.retry }));
    expect(calls).toHaveLength(3);
    expect(calls[2]!.args.pageIndex).toBe(0);
    await act(async () => calls[2]!.resolve(raster()));
    expect(failed).toHaveAttribute("data-state", "ready");
  });

  it("re-renders at the new resolution once the zoom settles", () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls } = fakeRenderer();
      const { rerender } = render(<Harness pages={[LETTER]} renderer={renderer} />);
      act(() => vi.advanceTimersByTime(1)); // the first scale is kept from here on
      rerender(<Harness pages={[LETTER]} zoom={200} renderer={renderer} />);
      // While the zoom is changing, the old request is dropped and nothing new is asked for.
      expect(calls).toHaveLength(1);
      expect(calls[0]!.cancel).toHaveBeenCalled();
      rerender(<Harness pages={[LETTER]} zoom={300} renderer={renderer} />);
      act(() => vi.advanceTimersByTime(100));
      rerender(<Harness pages={[LETTER]} zoom={200} renderer={renderer} />);
      act(() => vi.advanceTimersByTime(100));
      expect(calls).toHaveLength(1);
      act(() => vi.advanceTimersByTime(100));
      expect(calls).toHaveLength(2);
      expect(calls[1]!.args.scale).toBe(2.667);
    } finally {
      vi.useRealTimers();
    }
  });

  it("draws the pages again as soon as the zoom settles, the one on screen first (B3-09)", async () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls, active } = fakeRenderer();
      // The same pages on every render: the view keeps its place only within one document.
      const pages: PageSize[] = Array(100).fill(LETTER);
      function Delayed({ zoom }: { zoom: Zoom }) {
        const scroller = useRef<HTMLElement>(null);
        return (
          <main ref={scroller} data-testid="scroller">
            <DocumentView
              pages={pages}
              zoom={zoom}
              rotation={0}
              scrollContainer={scroller}
              doc={7}
              renderer={renderer}
            />
          </main>
        );
      }
      const { rerender } = render(<Delayed zoom={100} />);
      // Wide enough that the pages at 200% are drawn whole, not only the part on screen.
      const element = sizeScroller(800, 2400);
      scrollTo(element, PAGE_PADDING_PX + PITCH * 40);
      act(() => vi.advanceTimersByTime(250)); // REQUEST_DELAY_MS + NEARBY_EXTRA_DELAY_MS
      expect(calls.map((call) => call.args.pageIndex)).toEqual([40, 38, 39, 41, 42]);
      await act(async () => calls.forEach((call) => call.resolve(raster())));

      rerender(<Delayed zoom={200} />);
      act(() => element.dispatchEvent(new Event("scroll")));
      act(() => vi.advanceTimersByTime(150)); // RESCALE_DELAY_MS
      // The page on screen, already drawn, does not wait for the request delay.
      const redrawn = () => active().filter((call) => call.args.scale === 2.667);
      expect(redrawn().map((call) => call.args.pageIndex)).toEqual([40]);
      act(() => vi.advanceTimersByTime(150)); // NEARBY_EXTRA_DELAY_MS
      expect(redrawn().map((call) => call.args.pageIndex).sort((a, b) => a - b)).toEqual([38, 39, 40, 41, 42]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("draws only the part on screen sharp when zoomed far in (B3-09)", async () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls } = fakeRenderer();
      const pages: PageSize[] = Array(3).fill(LETTER);
      const { rerender } = render(<Harness pages={pages} renderer={renderer} />);
      const element = sizeScroller(900);
      scrollTo(element, 0);
      await act(async () => calls.forEach((call) => call.resolve(raster())));
      const before = calls.length;
      const page = screen.getByRole("img", { name: strings.canvas.page(1) });
      expect(page.hasAttribute("data-sharp")).toBe(true);

      // 400%: a page is 3264 x 4224 pixels, many times the 1000 x 900 on screen.
      rerender(<Harness pages={pages} renderer={renderer} zoom={400} />);
      act(() => element.dispatchEvent(new Event("scroll")));
      expect(page.hasAttribute("data-sharp")).toBe(false);
      act(() => vi.advanceTimersByTime(150)); // RESCALE_DELAY_MS
      // Underneath stays the page drawn at 100%; over it, only the part on screen is asked for,
      // with a sixteenth more on every side.
      const asked = calls.slice(before);
      expect(asked.map((call) => [call.args.pageIndex, call.args.scale])).toEqual([[0, 5.333]]);
      const part = asked[0]!.args.region!;
      expect(part.width).toBeGreaterThanOrEqual(1125);
      expect(part.width).toBeLessThanOrEqual(1127);
      expect(part.height).toBeGreaterThanOrEqual(1012);
      expect(part.height).toBeLessThanOrEqual(1015);
      const pixels = new Uint8ClampedArray(part.width * part.height * 4);
      await act(async () => asked[0]!.resolve({ width: part.width, height: part.height, pixels }));
      expect(page.hasAttribute("data-sharp")).toBe(true);
      const detail = page.querySelector<HTMLCanvasElement>("canvas[data-detail]")!;
      expect(detail.hidden).toBe(false);
      expect(parseFloat(detail.style.width)).toBeCloseTo((part.width / 3264) * 100);
      expect(detail.style.width.endsWith("%")).toBe(true);

      // A little scrolling stays within it; more asks for the next part once the view rests.
      scrollTo(element, element.scrollTop + 40);
      act(() => vi.advanceTimersByTime(500));
      expect(calls.length).toBe(before + 1);
      scrollTo(element, element.scrollTop + 400);
      expect(page.hasAttribute("data-sharp")).toBe(false);
      act(() => vi.advanceTimersByTime(99));
      expect(calls.length).toBe(before + 1);
      act(() => vi.advanceTimersByTime(1)); // DETAIL_DELAY_MS
      expect(calls.length).toBe(before + 2);
      expect(calls[before + 1]!.args.region!.y).toBeGreaterThan(part.y);
      // Until then, the part drawn before stays.
      expect(detail.hidden).toBe(false);

      // Back at 100%, the page drawn then is sharp again, and the part is no longer wanted.
      rerender(<Harness pages={pages} renderer={renderer} zoom={100} />);
      act(() => element.dispatchEvent(new Event("scroll")));
      act(() => vi.advanceTimersByTime(150));
      expect(calls[before + 1]!.cancel).toHaveBeenCalled();
      expect(calls.length).toBe(before + 2);
      expect(detail.hidden).toBe(true);
      expect(page.hasAttribute("data-sharp")).toBe(true);

      // Back at 400%, the part cancelled then is asked for again at once.
      rerender(<Harness pages={pages} renderer={renderer} zoom={400} />);
      act(() => element.dispatchEvent(new Event("scroll")));
      act(() => vi.advanceTimersByTime(150));
      expect(calls.length).toBe(before + 3);
      const again = calls[before + 2]!;
      expect(again.args).toEqual(calls[before + 1]!.args);

      // The new part is moved into place before it is drawn, never shown where the old one was.
      let drawnAt: string | null = null;
      putImageData.mockImplementation(() => {
        drawnAt = detail.style.top;
      });
      const next = again.args.region!;
      await act(async () =>
        again.resolve({
          width: next.width,
          height: next.height,
          pixels: new Uint8ClampedArray(next.width * next.height * 4),
        }),
      );
      expect(drawnAt).not.toBeNull();
      expect(parseFloat(drawnAt!)).toBeCloseTo((next.y / 4224) * 100);
      expect(drawnAt!.endsWith("%")).toBe(true);
      expect(page.hasAttribute("data-sharp")).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not take a page drawn for the document before as drawn (B3-09)", async () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls } = fakeRenderer();
      const pages: PageSize[] = Array(3).fill(LETTER);
      function Switching({ doc }: { doc: number }) {
        const scroller = useRef<HTMLElement>(null);
        return (
          <main ref={scroller} data-testid="scroller">
            <DocumentView
              pages={pages}
              zoom={100}
              rotation={0}
              scrollContainer={scroller}
              doc={doc}
              renderer={renderer}
            />
          </main>
        );
      }
      const { rerender } = render(<Switching doc={7} />);
      const element = sizeScroller(900);
      scrollTo(element, 0);
      act(() => vi.advanceTimersByTime(250)); // REQUEST_DELAY_MS + NEARBY_EXTRA_DELAY_MS
      await act(async () => calls.forEach((call) => call.resolve(raster())));
      const page = screen.getByRole("img", { name: strings.canvas.page(1) });
      expect(page.hasAttribute("data-sharp")).toBe(true);
      const before = calls.length;

      // Another document in the same view: its pages are not sharp until drawn, and wait like
      // any page just shown.
      rerender(<Switching doc={8} />);
      expect(page.hasAttribute("data-sharp")).toBe(false);
      act(() => vi.advanceTimersByTime(99));
      expect(calls.length).toBe(before);
      act(() => vi.advanceTimersByTime(1)); // REQUEST_DELAY_MS
      expect(calls.slice(before).map((call) => [call.args.doc, call.args.pageIndex])).toEqual([[8, 0]]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("reports the page being read and scrolls to a page on request", () => {
    const onPage = vi.fn();
    const view = createRef<DocumentViewHandle>();
    render(<Harness pages={Array(20).fill(LETTER)} onPage={onPage} view={view} />);
    const scroller = sizeScroller(800);

    // Browsers fire `scroll` after scrollTop changes; jsdom does not.
    act(() => {
      view.current!.scrollToPage(10);
      scroller.dispatchEvent(new Event("scroll"));
    });
    expect(onPage).toHaveBeenLastCalledWith(10);
    expect(mountedPages()).toContain(10);
  });

  it("keeps the right-hand page when jumped to in twoPageCover view until scrolled away", () => {
    const onPage = vi.fn();
    const view = createRef<DocumentViewHandle>();
    render(
      <Harness
        pages={Array(10).fill(LETTER)}
        layoutMode="twoPageCover"
        onPage={onPage}
        view={view}
      />,
    );
    const scroller = sizeScroller(800);

    // Jump to page 5 (right-hand page of row 2: pages 4 & 5).
    act(() => {
      view.current!.scrollToPage(5);
      scroller.dispatchEvent(new Event("scroll"));
    });
    expect(onPage).toHaveBeenLastCalledWith(5);

    // Scrolling within row 2 stays on page 5.
    act(() => {
      scroller.dispatchEvent(new Event("scroll"));
    });
    expect(onPage).toHaveBeenLastCalledWith(5);

    // Scrolling to row 0 (top) switches back to row 0's page (page 1).
    act(() => {
      scroller.scrollTop = 0;
      scroller.dispatchEvent(new Event("scroll"));
    });
    expect(onPage).toHaveBeenLastCalledWith(1);
  });

  it("without a renderer (demo data) pages stay placeholders", () => {
    render(<Harness pages={[LETTER]} />);
    expect(screen.getByRole("img", { name: "第 1 頁" })).toHaveAttribute("data-state", "loading");
  });

  it("does not render pages that only flash by", () => {
    vi.useFakeTimers();
    try {
      const { renderer, calls } = fakeRenderer();
      function Delayed() {
        const scroller = useRef<HTMLElement>(null);
        return (
          <main ref={scroller} data-testid="scroller">
            <DocumentView
              pages={Array(100).fill(LETTER)}
              zoom={100}
              rotation={0}
              scrollContainer={scroller}
              doc={7}
              renderer={renderer}
            />
          </main>
        );
      }
      render(<Delayed />);
      const element = sizeScroller(800);
      scrollTo(element, 0);
      // Fly past pages 20-40 faster than the request delay.
      for (let page = 20; page <= 40; page += 5) scrollTo(element, PAGE_PADDING_PX + PITCH * page);
      expect(calls).toHaveLength(0);
      act(() => vi.advanceTimersByTime(100)); // REQUEST_DELAY_MS
      // Only the pages where the scroll stopped are rendered, the one on screen first.
      expect(calls.map((call) => call.args.pageIndex)).toEqual([40]);
      act(() => vi.advanceTimersByTime(150)); // NEARBY_EXTRA_DELAY_MS
      expect(calls.map((call) => call.args.pageIndex).sort((a, b) => a - b)).toEqual([38, 39, 40, 41, 42]);
    } finally {
      vi.useRealTimers();
    }
  });

  describe("zoom and rotation (MVP-08)", () => {
    const pages: PageSize[] = Array(100).fill(LETTER);

    it("Ctrl+wheel zooms in and out instead of the WebView, plain wheel scrolls", () => {
      const onZoomStep = vi.fn();
      render(<Harness pages={pages} onZoomStep={onZoomStep} />);
      const scroller = sizeScroller(800);
      const wheel = (init: WheelEventInit) => {
        const event = new WheelEvent("wheel", { cancelable: true, ...init });
        scroller.dispatchEvent(event);
        return event;
      };

      expect(wheel({ ctrlKey: true, deltaY: -100 }).defaultPrevented).toBe(true);
      expect(onZoomStep).toHaveBeenLastCalledWith(1);
      wheel({ ctrlKey: true, deltaY: 100 });
      expect(onZoomStep).toHaveBeenLastCalledWith(-1);
      // Small (touchpad) deltas add up to one step.
      wheel({ ctrlKey: true, deltaY: -30 });
      expect(onZoomStep).toHaveBeenCalledTimes(2);
      wheel({ ctrlKey: true, deltaY: -30 });
      expect(onZoomStep).toHaveBeenCalledTimes(3);

      expect(wheel({ deltaY: 100 }).defaultPrevented).toBe(false);
      expect(onZoomStep).toHaveBeenCalledTimes(3);
    });

    it("stays on page 50 when zooming to 400% and back", () => {
      const onPage = vi.fn();
      const { rerender } = render(<Harness pages={pages} onPage={onPage} />);
      const scroller = sizeScroller(800, 1000);
      const start = PAGE_PADDING_PX + PITCH * 49 + 200; // 200 px into page 50
      scrollTo(scroller, start);
      expect(onPage).toHaveBeenLastCalledWith(50);

      rerender(<Harness pages={pages} zoom={400} onPage={onPage} />);
      act(() => scroller.dispatchEvent(new Event("scroll")));
      expect(onPage).toHaveBeenLastCalledWith(50);
      expect(scroller.scrollLeft).toBeGreaterThan(0); // the page is wider than the window now
      const page = screen.getByRole("img", { name: "第 50 頁" });
      expect(parseFloat(page.style.left)).toBe(PAGE_PADDING_PX);

      rerender(<Harness pages={pages} zoom={100} onPage={onPage} />);
      act(() => scroller.dispatchEvent(new Event("scroll")));
      expect(onPage).toHaveBeenLastCalledWith(50);
      expect(scroller.scrollTop).toBeCloseTo(start, 0);
      expect(scroller.scrollLeft).toBe(0);
    });

    it("the page being read keeps its bitmap while zooming (it never unmounts)", async () => {
      const { renderer, calls } = fakeRenderer();
      const { rerender } = render(<Harness pages={pages} renderer={renderer} />);
      const scroller = sizeScroller(800, 1000);
      scrollTo(scroller, PAGE_PADDING_PX + PITCH * 49 + 200);
      const page50 = screen.getByRole("img", { name: "第 50 頁" });
      const request = calls.find((call) => call.args.pageIndex === 49)!;
      await act(async () => request.resolve(raster()));
      expect(page50).toHaveAttribute("data-state", "ready");

      for (const zoom of [110, 125, 150, 200, 400]) {
        rerender(<Harness pages={pages} zoom={zoom} renderer={renderer} />);
        expect(screen.getByRole("img", { name: "第 50 頁" })).toBe(page50);
      }
      expect(page50).toHaveAttribute("data-state", "ready");
    });

    it("two zoom steps before the scroll event arrives still keep the page", () => {
      const onPage = vi.fn();
      const { rerender } = render(<Harness pages={pages} onPage={onPage} />);
      const scroller = sizeScroller(800, 1000);
      scrollTo(scroller, PAGE_PADDING_PX + PITCH * 49 + 200);

      rerender(<Harness pages={pages} zoom={200} onPage={onPage} />);
      rerender(<Harness pages={pages} zoom={400} onPage={onPage} />);
      act(() => scroller.dispatchEvent(new Event("scroll")));
      expect(onPage).toHaveBeenLastCalledWith(50);
    });

    it("keeps the page when rotating, with swapped page sizes", () => {
      const onPage = vi.fn();
      const { rerender } = render(<Harness pages={pages} onPage={onPage} />);
      const scroller = sizeScroller(800, 1200);
      scrollTo(scroller, PAGE_PADDING_PX + PITCH * 29 + 100);
      expect(onPage).toHaveBeenLastCalledWith(30);

      rerender(<Harness pages={pages} rotation={90} onPage={onPage} />);
      act(() => scroller.dispatchEvent(new Event("scroll")));
      expect(onPage).toHaveBeenLastCalledWith(30);
      const page = screen.getByRole("img", { name: "第 30 頁" });
      expect(parseFloat(page.style.width)).toBeCloseTo(792 * CSS_PX_PER_PT);
      expect(parseFloat(page.style.height)).toBeCloseTo(612 * CSS_PX_PER_PT);
      // The scroll range follows: 100 landscape pages are shorter than 100 portrait ones.
      const content = scroller.firstElementChild as HTMLElement;
      expect(parseFloat(content.style.height)).toBeLessThan(PITCH * 100);
    });
  });

  describe("search highlights (MVP-10)", () => {
    const pages = Array(20).fill(LETTER);
    const line = (x: number, y: number) => ({
      ul: { x, y },
      ur: { x: x + 72, y },
      ll: { x, y: y + 12 },
      lr: { x: x + 72, y: y + 12 },
    });
    const highlights: Highlights = {
      hits: [
        { pageIndex: 0, quads: [line(72, 72)] },
        // Two lines: one hit, one outline around each line.
        { pageIndex: 1, quads: [line(72, 144), line(72, 156)] },
        { pageIndex: 12, quads: [line(300, 600)] },
      ],
      current: 1,
    };
    const polygons = (page: number, selector = "polygon") =>
      Array.from(screen.getByRole("img", { name: `第 ${page} 頁` }).querySelectorAll(selector));

    it("marks every hit and outlines the current one", () => {
      render(<Harness pages={pages} highlights={highlights} />);
      sizeScroller(800);
      scrollTo(screen.getByTestId("scroller"), 0);

      expect(polygons(1)).toHaveLength(1);
      expect(polygons(1, "[data-current]")).toHaveLength(0);
      expect(polygons(2, "polygon:not([data-current])")).toHaveLength(2);
      expect(polygons(2, "[data-current]").map((polygon) => polygon.getAttribute("points"))).toEqual([
        "96,192 192,192 192,208 96,208",
        "96,208 192,208 192,224 96,224",
      ]);
      expect(polygons(3)).toHaveLength(0);
    });

    it("keeps the marks on the text when zoomed and rotated", () => {
      const { rerender } = render(<Harness pages={pages} highlights={highlights} />);
      sizeScroller(800, 1200);
      scrollTo(screen.getByTestId("scroller"), 0);

      rerender(<Harness pages={pages} zoom={200} highlights={highlights} />);
      expect(polygons(1)[0]!.getAttribute("points")).toBe("192,192 384,192 384,224 192,224");
      rerender(<Harness pages={pages} zoom={200} rotation={90} highlights={highlights} />);
      const page = screen.getByRole("img", { name: "第 1 頁" });
      expect(page.querySelector("svg")!.getAttribute("viewBox")).toBe(`0 0 ${page.style.width.replace("px", "")} ${page.style.height.replace("px", "")}`);
      expect(polygons(1)[0]!.getAttribute("points")).toBe("1920,192 1920,384 1888,384 1888,192");
    });

    it("scrolls a hit to a third of the way down the view", () => {
      const view = createRef<DocumentViewHandle>();
      render(<Harness pages={pages} highlights={highlights} view={view} />);
      const scroller = sizeScroller(900);
      scrollTo(scroller, 0);

      act(() => view.current!.revealHit(highlights.hits[2]!));
      expect(scroller.scrollTop).toBeCloseTo(PAGE_PADDING_PX + PITCH * 12 + 600 * CSS_PX_PER_PT - 300);
      act(() => scroller.dispatchEvent(new Event("scroll")));
      expect(polygons(13)).toHaveLength(1);
    });
  });

  describe("links (MVP-12)", () => {
    const pages = Array(20).fill(LETTER);
    const pageLink = (index: number, target: PageLink["target"]): PageLink => ({
      id: { pageIndex: 0, index },
      // 72 pt from the left, 80 pt from the top, 228 x 22 pt.
      rect: { x0: 72, y0: 80, x1: 300, y1: 102 },
      target,
    });
    const onFirstPage = [
      pageLink(0, { kind: "page", pageIndex: 2, x: null, y: null }),
      pageLink(1, { kind: "uri", uri: "https://example.invalid/‮fdp.exe" }),
      pageLink(2, { kind: "blocked", action: "launch", target: "calc.exe" }),
    ];
    const source = () => {
      const links = vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? onFirstPage : []));
      return { source: { links } satisfies LinkSource, links };
    };

    it("puts a button over each link, where the PDF puts it, named after what it does", async () => {
      const { source: links, links: asked } = source();
      render(<Harness pages={pages} links={links} />);
      sizeScroller(800);
      scrollTo(screen.getByTestId("scroller"), 0);

      const toPage = await screen.findByRole("button", { name: "前往第 3 頁" });
      expect(toPage.style.left).toBe(`${72 * CSS_PX_PER_PT}px`);
      expect(parseFloat(toPage.style.top)).toBeCloseTo(80 * CSS_PX_PER_PT);
      expect(parseFloat(toPage.style.width)).toBeCloseTo(228 * CSS_PX_PER_PT);
      // Hidden characters are written out, never applied.
      expect(screen.getByRole("button", { name: "https://example.invalid/[U+202E]fdp.exe" })).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "已封鎖：啟動外部程式" })).toBeInTheDocument();
      // Only the mounted pages are asked.
      expect(asked.mock.calls.map(([, page]) => page)).toEqual([0, 1, 2]);
    });

    it("follows zoom and rotation", async () => {
      const { source: links } = source();
      const { rerender } = render(<Harness pages={pages} links={links} />);
      sizeScroller(800, 1600);
      scrollTo(screen.getByTestId("scroller"), 0);
      await screen.findByRole("button", { name: "前往第 3 頁" });

      rerender(<Harness pages={pages} links={links} zoom={200} rotation={90} />);
      const turned = await screen.findByRole("button", { name: "前往第 3 頁" });
      // A wide area near the top becomes a tall one near the right edge.
      expect(parseFloat(turned.style.left)).toBeCloseTo((792 - 102) * CSS_PX_PER_PT * 2);
      expect(parseFloat(turned.style.top)).toBeCloseTo(72 * CSS_PX_PER_PT * 2);
      expect(parseFloat(turned.style.height)).toBeGreaterThan(parseFloat(turned.style.width));
    });

    it("reports hovering and activation, and does nothing else by itself", async () => {
      const { source: links } = source();
      const onLinkHover = vi.fn();
      const onLinkActivate = vi.fn();
      render(<Harness pages={pages} links={links} onLinkHover={onLinkHover} onLinkActivate={onLinkActivate} />);
      sizeScroller(800);
      scrollTo(screen.getByTestId("scroller"), 0);
      const user = userEvent.setup();

      const blocked = await screen.findByRole("button", { name: "已封鎖：啟動外部程式" });
      await user.hover(blocked);
      expect(onLinkHover).toHaveBeenLastCalledWith("已封鎖：啟動外部程式");
      await user.click(blocked);
      expect(onLinkActivate).toHaveBeenCalledWith(onFirstPage[2]);
      await user.unhover(blocked);
      expect(onLinkHover).toHaveBeenLastCalledWith(null);
    });

    it("has no links without a source or when asking fails", async () => {
      const failing = { links: vi.fn(() => Promise.reject({ code: "workerCrashed", message: "" })) } satisfies LinkSource;
      render(<Harness pages={pages} links={failing} />);
      sizeScroller(800);
      scrollTo(screen.getByTestId("scroller"), 0);
      await act(async () => {});
      expect(screen.queryAllByRole("button")).toEqual([]);
    });
  });

  describe("selecting text (MVP-15)", () => {
    const pages = Array(3).fill(LETTER);
    /** A horizontal line from (x, y) in page points, 6 pt per character and 12 pt high. */
    const textLine = (text: string, x: number, y: number): TextLine => {
      const count = Array.from(text).length;
      return {
        text,
        quad: { ul: { x, y }, ur: { x: x + count * 6, y }, ll: { x, y: y + 12 }, lr: { x: x + count * 6, y: y + 12 } },
        edges: Array.from({ length: count + 1 }, (_, i) => i * 6),
      };
    };
    const texts: PageText[] = [
      { lines: [textLine("Hello world", 72, 100), textLine("中文字", 72, 120)], truncated: false, recognised: false },
      { lines: [textLine("Second page", 72, 100)], truncated: false, recognised: false },
      // A scanned page: no text layer.
      { lines: [], truncated: false, recognised: false },
    ];
    const source = () => createTextSource({ getPageText: (_doc, page) => Promise.resolve(texts[page]!) });

    /** Client coordinates of a point on a page, in page points (jsdom puts the view at 0, 0). */
    const at = (index: number, x: number, y: number, rotation: 0 | 90 = 0) => {
      const layout = layoutPages(pages, rotation, 1);
      const box = layout.boxes[index]!;
      const point = pageToBox({ x, y }, LETTER, rotation, box);
      return { clientX: pageLeft(box, contentWidth(layout, 1000)) + point.x, clientY: box.top + point.y };
    };

    async function setUp(props: Partial<HarnessProps> = {}) {
      const view = createRef<DocumentViewHandle>();
      const utils = render(<Harness pages={pages} text={source()} view={view} {...props} />);
      const scroller = sizeScroller(800);
      scrollTo(scroller, 0);
      // The mounted pages' text arrives.
      await act(async () => {});
      const root = scroller.firstElementChild as HTMLElement;
      const press = (point: ReturnType<typeof at>, detail = 1, shiftKey = false) =>
        fireEvent.mouseDown(root, { button: 0, detail, shiftKey, ...point });
      const drag = (from: ReturnType<typeof at>, to: ReturnType<typeof at>) => {
        press(from);
        fireEvent.mouseMove(window, to);
        fireEvent.mouseUp(window, to);
      };
      return { ...utils, view, root, press, drag, copied: () => view.current!.selectedText() };
    }

    it("selects by dragging over the text, draws the selection and copies it", async () => {
      const onSelectionChange = vi.fn();
      const { drag, copied } = await setUp({ onSelectionChange });

      // From before "H" to just after "o".
      drag(at(0, 73, 106), at(0, 101, 106));
      expect(await copied()).toBe("Hello");
      expect(onSelectionChange).toHaveBeenLastCalledWith(true);
      const polygon = document.querySelector("[data-selection='1'] polygon")!;
      expect(polygon.getAttribute("points")).toBe("96,133.33 136,133.33 136,149.33 96,149.33");
    });

    it("selects a word with a double click and a line with a triple click", async () => {
      const { press, copied } = await setUp();
      press(at(0, 72 + 6 * 7 + 1, 106), 2);
      fireEvent.mouseUp(window);
      expect(await copied()).toBe("world");
      press(at(0, 80, 125), 3);
      fireEvent.mouseUp(window);
      expect(await copied()).toBe("中文字");
    });

    it("selects across pages, and a press beside the text clears the selection", async () => {
      const onSelectionChange = vi.fn();
      const { drag, press, copied, view } = await setUp({ onSelectionChange });
      drag(at(0, 72 + 6 * 6 + 1, 106), at(1, 72 + 6 * 6 + 1, 106));
      expect(await copied()).toBe("world\n中文字\nSecond");
      expect(document.querySelectorAll("[data-selection] polygon")).toHaveLength(3);

      press(at(0, 500, 700));
      fireEvent.mouseUp(window);
      expect(view.current!.hasSelection()).toBe(false);
      expect(await copied()).toBeNull();
      expect(onSelectionChange).toHaveBeenLastCalledWith(false);
      expect(document.querySelector("[data-selection]")).toBeNull();
    });

    it("extends the selection with Shift+click", async () => {
      const { drag, press, copied } = await setUp();
      drag(at(0, 73, 106), at(0, 101, 106));
      press(at(0, 72 + 6 * 11, 106), 1, true);
      fireEvent.mouseUp(window);
      expect(await copied()).toBe("Hello world");
    });

    it("says once that a page without text cannot be selected", async () => {
      const onNoText = vi.fn();
      const { press } = await setUp({ onNoText });
      press(at(2, 100, 100));
      fireEvent.mouseMove(window, at(2, 101, 100));
      expect(onNoText).not.toHaveBeenCalled();
      fireEvent.mouseMove(window, at(2, 200, 150));
      fireEvent.mouseMove(window, at(2, 300, 200));
      fireEvent.mouseUp(window);
      expect(onNoText).toHaveBeenCalledTimes(1);
    });

    it("shows the text cursor over text only", async () => {
      const { root } = await setUp();
      fireEvent.mouseMove(root, at(0, 80, 106));
      expect(root.style.cursor).toBe("text");
      fireEvent.mouseMove(root, at(0, 500, 700));
      expect(root.style.cursor).toBe("");
    });

    it("finds the same text when the view is rotated", async () => {
      const { drag, copied } = await setUp({ rotation: 90 });
      drag(at(0, 73, 106, 90), at(0, 101, 106, 90));
      expect(await copied()).toBe("Hello");
    });

    it("leaves presses on links to the links", async () => {
      const links = {
        links: vi.fn((_doc: number, page: number) =>
          Promise.resolve(
            page === 0
              ? [{ id: { pageIndex: 0, index: 0 }, rect: { x0: 72, y0: 98, x1: 138, y1: 114 }, target: { kind: "page", pageIndex: 1, x: null, y: null } } satisfies PageLink]
              : [],
          ),
        ),
      } satisfies LinkSource;
      const onLinkActivate = vi.fn();
      const { view } = await setUp({ links, onLinkActivate });
      const link = await screen.findByRole("button", { name: "前往第 2 頁" });
      fireEvent.mouseDown(link, { button: 0, detail: 1, ...at(0, 80, 106) });
      fireEvent.mouseMove(window, at(0, 101, 106));
      fireEvent.mouseUp(window);
      expect(view.current!.hasSelection()).toBe(false);
    });
  });

  describe("hidden tab (#510)", () => {
    it("keeps reading position and sends no renders when hidden and restored at numeric zoom", () => {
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
        const { renderer, calls } = fakeRenderer();
        const pages = Array(1000).fill(LETTER);
        const { rerender } = render(<Harness pages={pages} zoom={100} renderer={renderer} active={true} />);
        const scroller = screen.getByTestId("scroller");
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        // Scroll to page 300 (0-based index 299)
        const targetScroll = PAGE_PADDING_PX + PITCH * 299;
        scrollTo(scroller, targetScroll);
        expect(scroller.scrollTop).toBe(targetScroll);
        const initialCalls = calls.length;
        expect(initialCalls).toBeGreaterThan(0);

        // Hide tab: active becomes false, dimensions and scrollTop become 0
        rerender(<Harness pages={pages} zoom={100} renderer={renderer} active={false} />);
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 0 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
        scroller.scrollTop = 0;
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });

        // While hidden: no new render requests
        expect(calls.length).toBe(initialCalls);

        // Switch back: active becomes true, dimensions restored
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        rerender(<Harness pages={pages} zoom={100} renderer={renderer} active={true} />);
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });

        // Reading position is preserved
        expect(scroller.scrollTop).toBe(targetScroll);
      } finally {
        vi.unstubAllGlobals();
      }
    });

    it("stops measuring in the same commit when hidden before useEffect fires", () => {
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
        const { renderer, calls } = fakeRenderer();
        const pages = Array(1000).fill(LETTER);
        const onLayoutHide = (scroller: HTMLElement) => {
          Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 0 });
          Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
          scroller.scrollTop = 0;
          resizeCallback?.();
        };
        const { rerender } = render(
          <Harness pages={pages} zoom={100} renderer={renderer} active={true} onLayoutHide={onLayoutHide} />,
        );
        const scroller = screen.getByTestId("scroller");
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        // Scroll to page 300 (0-based index 299)
        const targetScroll = PAGE_PADDING_PX + PITCH * 299;
        scrollTo(scroller, targetScroll);
        expect(scroller.scrollTop).toBe(targetScroll);
        const initialCalls = calls.length;
        expect(initialCalls).toBeGreaterThan(0);

        // Hide tab: active becomes false. onLayoutHide fires in parent useLayoutEffect before useEffect!
        rerender(
          <Harness pages={pages} zoom={100} renderer={renderer} active={false} onLayoutHide={onLayoutHide} />,
        );

        // While hidden: no new render requests
        expect(calls.length).toBe(initialCalls);

        // Switch back: active becomes true, dimensions restored
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        rerender(
          <Harness pages={pages} zoom={100} renderer={renderer} active={true} onLayoutHide={onLayoutHide} />,
        );
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });

        // Reading position is preserved
        expect(scroller.scrollTop).toBe(targetScroll);
      } finally {
        vi.unstubAllGlobals();
      }
    });

    it("keeps reading position and sends no renders when hidden and restored at fitWidth zoom", () => {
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
        const { renderer, calls } = fakeRenderer();
        const pages = Array(1000).fill(LETTER);
        const viewRef = createRef<DocumentViewHandle>();
        const { rerender } = render(<Harness pages={pages} zoom="fitWidth" renderer={renderer} active={true} view={viewRef} />);
        const scroller = screen.getByTestId("scroller");
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });
        // Scroll to page 300
        act(() => {
          viewRef.current?.scrollToPage(300);
        });
        const targetScroll = scroller.scrollTop;
        expect(targetScroll).toBeGreaterThan(0);
        const initialCalls = calls.length;
        expect(initialCalls).toBeGreaterThan(0);

        // Hide tab: active becomes false, dimensions and scrollTop become 0
        rerender(<Harness pages={pages} zoom="fitWidth" renderer={renderer} active={false} view={viewRef} />);
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 0 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 0 });
        scroller.scrollTop = 0;
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });

        // While hidden: no new render requests
        expect(calls.length).toBe(initialCalls);

        // Switch back: active becomes true, dimensions restored
        Object.defineProperty(scroller, "clientWidth", { configurable: true, value: 1000 });
        Object.defineProperty(scroller, "clientHeight", { configurable: true, value: 800 });
        rerender(<Harness pages={pages} zoom="fitWidth" renderer={renderer} active={true} view={viewRef} />);
        act(() => {
          resizeCallback?.();
          scroller.dispatchEvent(new Event("scroll"));
        });

        // Reading position is preserved
        expect(scroller.scrollTop).toBe(targetScroll);
      } finally {
        vi.unstubAllGlobals();
      }
    });
  });

  describe("non-continuous view (#831)", () => {
    it("mounts only the current row across single, twoPage, and twoPageCover layouts with single-row scroll height", () => {
      const { renderer, calls } = fakeRenderer();
      const pages = Array(10).fill(LETTER);
      const { rerender } = render(
        <Harness pages={pages} zoom={100} layoutMode="single" continuous={false} renderer={renderer} />,
      );
      const scroller = sizeScroller(1200, 1400);
      scrollTo(scroller, 0);

      // Single mode: only page 1 mounted, height equals 1 row + 2 * padding
      expect(mountedPages()).toEqual([1]);
      expect(calls.map((c) => c.args.pageIndex)).toEqual([0]);
      const expectedSingleHeight = 792 * CSS_PX_PER_PT + 2 * PAGE_PADDING_PX;
      const content = scroller.firstElementChild as HTMLElement;
      expect(parseFloat(content.style.height)).toBeCloseTo(expectedSingleHeight);

      // Two-page mode: only pages 1 and 2 mounted
      rerender(<Harness pages={pages} zoom={100} layoutMode="twoPage" continuous={false} renderer={renderer} />);
      expect(mountedPages()).toEqual([1, 2]);

      // Two-page cover mode: row 0 has only cover page 1, then PageDown shows row 1 [2, 3]
      rerender(<Harness pages={pages} zoom={100} layoutMode="twoPageCover" continuous={false} renderer={renderer} />);
      expect(mountedPages()).toEqual([1]);
      fireEvent.keyDown(scroller, { key: "PageDown" });
      expect(mountedPages()).toEqual([2, 3]);
    });

    it("turns rows with keyboard keys when at edge, and scrolls inside a zoomed row first", () => {
      const onPage = vi.fn();
      const pages = Array(6).fill(LETTER);
      render(<Harness pages={pages} zoom={100} continuous={false} onPage={onPage} />);
      // Viewport 1200 px tall > 1088 px row height -> fits vertically, turns immediately.
      const scroller = sizeScroller(1200, 1000);
      scrollTo(scroller, 0);
      expect(mountedPages()).toEqual([1]);

      fireEvent.keyDown(scroller, { key: "PageDown" });
      expect(mountedPages()).toEqual([2]);
      expect(onPage).toHaveBeenLastCalledWith(2);

      fireEvent.keyDown(scroller, { key: "ArrowDown" });
      expect(mountedPages()).toEqual([3]);

      fireEvent.keyDown(scroller, { key: "ArrowRight" });
      expect(mountedPages()).toEqual([4]);

      fireEvent.keyDown(scroller, { key: " " });
      expect(mountedPages()).toEqual([5]);

      fireEvent.keyDown(scroller, { key: "End" });
      expect(mountedPages()).toEqual([6]);
      expect(onPage).toHaveBeenLastCalledWith(6);

      fireEvent.keyDown(scroller, { key: "Home" });
      expect(mountedPages()).toEqual([1]);
      expect(onPage).toHaveBeenLastCalledWith(1);

      // Now shrink viewport height to 800 px so row height (1088 px) exceeds viewport -> scrolls within row first.
      sizeScroller(800, 1000);
      scrollTo(scroller, 0);
      fireEvent.keyDown(scroller, { key: "PageDown" });
      expect(mountedPages()).toEqual([1]);
      expect(scroller.scrollTop).toBeGreaterThan(0);

      // At bottom of row 0, PageDown advances to row 1 at the top (scrollTop = 0).
      const rowLayout = singleRowLayout(layoutPages(pages, 0, 1), 0);
      const maxTop = rowEndScrollTop(rowLayout, 800);
      scrollTo(scroller, maxTop);
      fireEvent.keyDown(scroller, { key: "PageDown" });
      expect(mountedPages()).toEqual([2]);
      expect(scroller.scrollTop).toBe(0);

      // At top of row 1, ArrowUp / PageUp goes back to row 0 at its bottom (maxTop).
      fireEvent.keyDown(scroller, { key: "ArrowUp" });
      expect(mountedPages()).toEqual([1]);
      expect(scroller.scrollTop).toBeCloseTo(maxTop);
    });

    it("scrolls sideways with ArrowLeft/ArrowRight when zoomed wider than viewport before turning rows", () => {
      const pages = Array(4).fill(LETTER);
      render(<Harness pages={pages} zoom={400} continuous={false} />);
      const scroller = sizeScroller(5000, 1000);
      scrollTo(scroller, 0);
      expect(mountedPages()).toEqual([1]);

      // Row is wider than 1000 px: ArrowRight scrolls right inside page 1 first.
      fireEvent.keyDown(scroller, { key: "ArrowRight" });
      expect(mountedPages()).toEqual([1]);
      expect(scroller.scrollLeft).toBeGreaterThan(0);

      // Jump to right edge, then ArrowRight turns to page 2.
      const rowLayout = singleRowLayout(layoutPages(pages, 0, 4), 0);
      const maxLeft = contentWidth(rowLayout, 1000) - 1000;
      act(() => {
        scroller.scrollLeft = maxLeft;
        scroller.dispatchEvent(new Event("scroll"));
      });
      fireEvent.keyDown(scroller, { key: "ArrowRight" });
      expect(mountedPages()).toEqual([2]);
    });

    it("turns at most one row per wheel/trackpad gesture and does not turn when reaching edge mid-gesture", () => {
      vi.useFakeTimers();
      try {
        const pages = Array(6).fill(LETTER);
        render(<Harness pages={pages} zoom={100} continuous={false} />);
        const scroller = sizeScroller(800, 1000);
        scrollTo(scroller, 0);
        expect(mountedPages()).toEqual([1]);

        const rowLayout = singleRowLayout(layoutPages(pages, 0, 1), 0);
        const maxTop = rowEndScrollTop(rowLayout, 800);

        // 1. Gesture starting away from bottom (scrollTop = 0 < maxTop): even if view hits bottom mid-gesture, no row turn.
        act(() => {
          scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
        });
        scrollTo(scroller, maxTop);
        act(() => {
          vi.advanceTimersByTime(16);
          scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
          vi.advanceTimersByTime(16);
          scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
        });
        expect(mountedPages()).toEqual([1]);

        // 2. After gesture pause (> 250ms), new gesture starts ALREADY at bottom: turns at most 1 row despite inertia tail.
        act(() => {
          vi.advanceTimersByTime(300);
          for (let i = 0; i < 6; i++) {
            scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
            vi.advanceTimersByTime(16);
          }
        });
        expect(mountedPages()).toEqual([2]);
        expect(scroller.scrollTop).toBe(0);

        // 3. Scroll to bottom of page 2, then after > 250ms pause a new gesture turns to page 3.
        scrollTo(scroller, maxTop);
        act(() => {
          vi.advanceTimersByTime(300);
          scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
        });
        expect(mountedPages()).toEqual([3]);

        // 4. Scrolling up at top edge goes back to page 2 at its bottom (maxTop).
        act(() => {
          vi.advanceTimersByTime(300);
          scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: -120 }));
        });
        expect(mountedPages()).toEqual([2]);
        expect(scroller.scrollTop).toBeCloseTo(maxTop);

        // 5. When the row fits inside the viewport (maxTop === 0, e.g. fitPage), a single inertial gesture still turns at most one row.
        sizeScroller(1400, 1000);
        scrollTo(scroller, 0);
        act(() => {
          vi.advanceTimersByTime(300);
          for (let i = 0; i < 6; i++) {
            scroller.dispatchEvent(new WheelEvent("wheel", { cancelable: true, deltaY: 120 }));
            vi.advanceTimersByTime(16);
          }
        });
        expect(mountedPages()).toEqual([3]);
      } finally {
        vi.useRealTimers();
      }
    });

    it("keeps reading position via anchor when toggling continuous and switching layoutMode", () => {
      const onPage = vi.fn();
      const pages = Array(10).fill(LETTER);
      const { rerender } = render(<Harness pages={pages} zoom={100} continuous={true} onPage={onPage} />);
      const scroller = sizeScroller(800, 1400);
      scrollTo(scroller, PAGE_PADDING_PX + PITCH * 4);
      expect(onPage).toHaveBeenLastCalledWith(5);

      // Turn continuous scrolling off: stays on page 5.
      rerender(<Harness pages={pages} zoom={100} continuous={false} onPage={onPage} />);
      expect(mountedPages()).toEqual([5]);
      expect(onPage).toHaveBeenLastCalledWith(5);

      // Switch to twoPageCover while non-continuous: shows row containing page 5 (pages 4 and 5).
      rerender(<Harness pages={pages} zoom={100} layoutMode="twoPageCover" continuous={false} onPage={onPage} />);
      expect(mountedPages()).toEqual([4, 5]);

      // Turn continuous scrolling back on: keeps page 4/5 in view at continuous offset.
      rerender(<Harness pages={pages} zoom={100} layoutMode="twoPageCover" continuous={true} onPage={onPage} />);
      expect(mountedPages()).toContain(5);
      expect(scroller.scrollTop).toBeGreaterThan(0);
    });

    it("supports scrollToPage, scrollToLocation, revealHit, text selection, OCR status, and annotations", async () => {
      const view = createRef<DocumentViewHandle>();
      const onPage = vi.fn();
      const onRecognised = vi.fn();
      const onAnnotationEdit = vi.fn();
      const pages = Array(15).fill(LETTER);
      const line = (x: number, y: number) => ({
        ul: { x, y },
        ur: { x: x + 72, y },
        ll: { x, y: y + 12 },
        lr: { x: x + 72, y: y + 12 },
      });
      const textLine = (text: string, x: number, y: number): TextLine => {
        const count = Array.from(text).length;
        return {
          text,
          quad: { ul: { x, y }, ur: { x: x + count * 6, y }, ll: { x, y: y + 12 }, lr: { x: x + count * 6, y: y + 12 } },
          edges: Array.from({ length: count + 1 }, (_, i) => i * 6),
        };
      };
      const textSource = createTextSource({
        getPageText: (_doc, page) =>
          Promise.resolve({
            lines: [textLine(`Page ${page + 1}`, 72, 100)],
            truncated: false,
            recognised: page === 4,
          } satisfies PageText),
      });
      const annot: PageAnnotation = {
        id: 42,
        kind: "note",
        rect: { x0: 72, y0: 200, x1: 92, y1: 220 },
        color: null,
        text: "Hello",
        picture: null,
        lineEnds: null,
        vertices: null,
        shapeCloudy: false,
        shapeColor: null,
        shapeWidth: null,
        replies: [],
      };
      const annotations = createAnnotationSource({
        getPageAnnotations: (_doc, page) => Promise.resolve(page === 4 ? [annot] : []),
      });
      const highlights: Highlights = {
        hits: [{ pageIndex: 12, quads: [line(300, 600)] }],
        current: 0,
      };

      render(
        <Harness
          pages={pages}
          zoom={100}
          continuous={false}
          view={view}
          onPage={onPage}
          onRecognised={onRecognised}
          text={textSource}
          annotations={annotations}
          onAnnotationEdit={onAnnotationEdit}
          highlights={highlights}
        />,
      );
      const scroller = sizeScroller(800, 1000);
      scrollTo(scroller, 0);

      // Jump to page 5 with scrollToPage: mounts page 5, loads OCR recognised flag & annotations.
      act(() => {
        view.current!.scrollToPage(5);
      });
      await act(async () => {});
      expect(mountedPages()).toEqual([5]);
      expect(onPage).toHaveBeenLastCalledWith(5);
      expect(onRecognised).toHaveBeenCalledWith(4, true);
      expect(screen.getByRole("button", { name: strings.annotations.noteSaying("Hello") })).toBeInTheDocument();

      // Select text on page 5 in non-continuous mode.
      const row4 = singleRowLayout(layoutPages(pages, 0, 1), 4);
      const box = row4.boxes[4]!;
      const left = pageLeft(box, contentWidth(row4, 1000));
      const p1 = pageToBox({ x: 73, y: 106 }, LETTER, 0, box);
      const p2 = pageToBox({ x: 110, y: 106 }, LETTER, 0, box);
      const root = scroller.firstElementChild as HTMLElement;
      fireEvent.mouseDown(root, { button: 0, detail: 1, clientX: left + p1.x, clientY: box.top + p1.y });
      fireEvent.mouseMove(window, { clientX: left + p2.x, clientY: box.top + p2.y });
      fireEvent.mouseUp(window, { clientX: left + p2.x, clientY: box.top + p2.y });
      expect(await view.current!.selectedText()).toBe("Page 5");

      // scrollToLocation restores in-row scrollTop.
      act(() => {
        view.current!.scrollToLocation({ page: 5, scrollTop: 150 });
      });
      expect(scroller.scrollTop).toBe(150);

      // revealHit jumps to page 13 (index 12) and highlights the hit.
      act(() => {
        view.current!.revealHit(highlights.hits[0]!);
      });
      expect(mountedPages()).toEqual([13]);
      expect(onPage).toHaveBeenLastCalledWith(13);
      expect(screen.getByRole("img", { name: "第 13 頁" }).querySelectorAll("[data-highlights] polygon[data-current]")).toHaveLength(1);
    });
  });
});
