import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type {
  AnnotationId,
  AnnotationSummary,
  AnnotationSummaryItem,
  DocumentId,
} from "@/ipc/generated/contract";
import { AnnotationsListPanel } from "./AnnotationsListPanel";
import type { AnnotationsListApi } from "./listApi";

const dummyRect = { x0: 10, y0: 10, x1: 100, y1: 50 };

const sampleItems: AnnotationSummaryItem[] = [
  {
    id: 101 as AnnotationId,
    pageIndex: 0,
    kind: "highlight",
    rect: dummyRect,
    text: "Highlighted text on page 1",
    replies: [],
  },
  {
    id: 102 as AnnotationId,
    pageIndex: 0,
    kind: "note",
    rect: dummyRect,
    text: "Note content on page 1",
    replies: [],
  },
  {
    id: 103 as AnnotationId,
    pageIndex: 1,
    kind: "textBox",
    rect: dummyRect,
    text: "Text box on page 2",
    replies: [],
  },
  {
    id: 104 as AnnotationId,
    pageIndex: 1,
    kind: "ink",
    rect: dummyRect,
    text: "",
    replies: [],
  },
  {
    id: 105 as AnnotationId,
    pageIndex: 2,
    kind: "stamp",
    rect: dummyRect,
    text: "",
    replies: [],
  },
  {
    id: 106 as AnnotationId,
    pageIndex: 2,
    kind: "rectangle",
    rect: dummyRect,
    text: "",
    replies: [],
  },
  {
    id: 107 as AnnotationId,
    pageIndex: 3,
    kind: "underline",
    rect: dummyRect,
    text: "Underlined text on page 4",
    replies: [],
  },
  {
    id: 108 as AnnotationId,
    pageIndex: 3,
    kind: "arrow",
    rect: dummyRect,
    text: "",
    replies: [],
  },
];

function makeApi(summary: AnnotationSummary): AnnotationsListApi {
  return {
    getAnnotationSummary: vi.fn().mockResolvedValue(summary),
  };
}

describe("AnnotationsListPanel", () => {
  it("renders empty state when there are no annotations", async () => {
    const api = makeApi({ items: [], truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getByText("這份文件沒有註解")).toBeInTheDocument();
    });
  });

  it("renders annotations sorted by page with kinds and text", async () => {
    const api = makeApi({ items: sampleItems, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(8);
    });

    const items = screen.getAllByTestId("annotation-list-item");
    expect(items[0]).toHaveTextContent("螢光筆標示");
    expect(items[0]).toHaveTextContent("第 1 頁");
    expect(items[0]).toHaveTextContent("Highlighted text on page 1");

    expect(items[1]).toHaveTextContent("附註");
    expect(items[1]).toHaveTextContent("第 1 頁");
    expect(items[1]).toHaveTextContent("Note content on page 1");

    expect(items[3]).toHaveTextContent("手繪線條");
    expect(items[3]).toHaveTextContent("第 2 頁");

    expect(items[5]).toHaveTextContent("矩形");
    expect(items[5]).toHaveTextContent("第 3 頁");
  });

  it("filters annotations by kind", async () => {
    const user = userEvent.setup();
    const api = makeApi({ items: sampleItems, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(8);
    });

    const select = screen.getByTestId("annotation-filter-select");

    // Filter by textMark (highlight + underline)
    await user.selectOptions(select, "textMark");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(2);

    // Filter by note
    await user.selectOptions(select, "note");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);
    expect(screen.getByText("Note content on page 1")).toBeInTheDocument();

    // Filter by textBox
    await user.selectOptions(select, "textBox");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);
    expect(screen.getByText("Text box on page 2")).toBeInTheDocument();

    // Filter by ink
    await user.selectOptions(select, "ink");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);

    // Filter by stamp
    await user.selectOptions(select, "stamp");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);

    // Filter by shape (rectangle + arrow)
    await user.selectOptions(select, "shape");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(2);

    // Back to all
    await user.selectOptions(select, "all");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(8);
  });

  it("shows truncated banner when summary is truncated", async () => {
    const api = makeApi({ items: sampleItems.slice(0, 2), truncated: true });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getByTestId("annotation-truncated-banner")).toBeInTheDocument();
      expect(screen.getByText("註解過多，只列出前面的一部分")).toBeInTheDocument();
    });
  });

  it("places full text in accessible label and title", async () => {
    const longText = "A".repeat(200);
    const api = makeApi({
      items: [
        {
          id: 1 as AnnotationId,
          pageIndex: 0,
          kind: "highlight",
          rect: dummyRect,
          text: longText,
          replies: [],
        },
      ],
      truncated: false,
    });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      const item = screen.getByTestId("annotation-list-item");
      expect(item).toHaveAttribute("aria-label", `第 1 頁 · 螢光筆標示：${longText}`);
      const textElem = item.querySelector("p");
      expect(textElem).toHaveAttribute("title", longText);
    });
  });

  it("prevents copy and has select-none class", async () => {
    const api = makeApi({ items: sampleItems, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getByTestId("annotations-list-panel")).toBeInTheDocument();
    });

    const panel = screen.getByTestId("annotations-list-panel");
    expect(panel).toHaveClass("select-none");

    const copyEvent = fireEvent.copy(panel);
    expect(copyEvent).toBe(false); // defaultPrevented is true
  });

  it("supports keyboard navigation with Arrow keys, Home, End, and Enter", async () => {
    const onJumpToAnnotation = vi.fn();
    const api = makeApi({ items: sampleItems, truncated: false });
    render(
      <AnnotationsListPanel
        doc={1 as DocumentId}
        api={api}
        delayMs={0}
        onJumpToAnnotation={onJumpToAnnotation}
      />,
    );

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(8);
    });

    const items = screen.getAllByTestId("annotation-list-item");

    // Press ArrowDown to move to second item
    items[0]!.focus();
    fireEvent.keyDown(items[0]!, { key: "ArrowDown" });
    expect(items[1]).toHaveAttribute("aria-current", "true");
    expect(items[1]).toHaveFocus();

    // Activate second item
    fireEvent.click(items[1]!);
    expect(onJumpToAnnotation).toHaveBeenCalledWith(0, 102);

    // Press End to move to last item
    fireEvent.keyDown(items[1]!, { key: "End" });
    expect(items[7]).toHaveAttribute("aria-current", "true");

    // Press Home to move to first item
    fireEvent.keyDown(items[7]!, { key: "Home" });
    expect(items[0]).toHaveAttribute("aria-current", "true");

    // Click on item
    fireEvent.click(items[2]!);
    expect(onJumpToAnnotation).toHaveBeenCalledWith(1, 103);
  });

  it("discards outdated summary responses when doc changes", async () => {
    let resolveFirst: (s: AnnotationSummary) => void = () => {};
    let resolveSecond: (s: AnnotationSummary) => void = () => {};

    const api: AnnotationsListApi = {
      getAnnotationSummary: vi.fn().mockImplementation((doc: DocumentId) => {
        if (doc === 1) {
          return new Promise((res) => {
            resolveFirst = res;
          });
        }
        return new Promise((res) => {
          resolveSecond = res;
        });
      }),
    };

    const { rerender } = render(
      <AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />,
    );

    // Doc changes to 2 before first resolves
    rerender(<AnnotationsListPanel doc={2 as DocumentId} api={api} delayMs={0} />);

    // Now first resolves with old items
    resolveFirst({
      items: [sampleItems[0]!],
      truncated: false,
    });

    // Old response should NOT appear
    await new Promise((r) => setTimeout(r, 10));
    expect(screen.queryByText("Highlighted text on page 1")).not.toBeInTheDocument();

    // Second resolves with new item
    resolveSecond({
      items: [sampleItems[2]!],
      truncated: false,
    });

    await waitFor(() => {
      expect(screen.getByText("Text box on page 2")).toBeInTheDocument();
    });
  });

  it("lists and filters polygon and polyLine annotations under shape (B7-10)", async () => {
    const user = userEvent.setup();
    const items = [
      ...sampleItems,
      {
        id: 109 as AnnotationId,
        pageIndex: 4,
        kind: "polygon",
        rect: dummyRect,
        text: "",
      },
      {
        id: 110 as AnnotationId,
        pageIndex: 4,
        kind: "polyLine",
        rect: dummyRect,
        text: "",
      },
    ] as unknown as AnnotationSummaryItem[];
    const api = makeApi({ items, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(10);
    });

    const rendered = screen.getAllByTestId("annotation-list-item");
    expect(rendered[8]).toHaveTextContent("多邊形");
    expect(rendered[9]).toHaveTextContent("折線");

    await user.selectOptions(screen.getByTestId("annotation-filter-select"), "shape");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(4);
  });

  it("lists and filters callout annotations (B7-10)", async () => {
    const user = userEvent.setup();
    const items = [
      ...sampleItems,
      {
        id: 111 as AnnotationId,
        pageIndex: 0,
        kind: "callout",
        rect: dummyRect,
        text: "Callout pointing to figure",
      },
    ] as unknown as AnnotationSummaryItem[];
    const api = makeApi({ items, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(9);
    });

    const rendered = screen.getAllByTestId("annotation-list-item");
    expect(rendered[8]).toHaveTextContent("圖說");
    expect(rendered[8]).toHaveTextContent("Callout pointing to figure");

    await user.selectOptions(screen.getByTestId("annotation-filter-select"), "callout");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);
    expect(screen.getByText("Callout pointing to figure")).toBeInTheDocument();
  });

  it("lists and filters symbol annotations (B9-01)", async () => {
    const user = userEvent.setup();
    const items = [
      ...sampleItems,
      {
        id: 112 as AnnotationId,
        pageIndex: 0,
        kind: "symbol",
        rect: dummyRect,
        text: "",
        replies: [],
      },
    ] as AnnotationSummaryItem[];
    const api = makeApi({ items, truncated: false });
    render(<AnnotationsListPanel doc={1 as DocumentId} api={api} delayMs={0} />);

    await waitFor(() => {
      expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(9);
    });

    const rendered = screen.getAllByTestId("annotation-list-item");
    expect(rendered[8]).toHaveTextContent("符號");

    await user.selectOptions(screen.getByTestId("annotation-filter-select"), "symbol");
    expect(screen.getAllByTestId("annotation-list-item")).toHaveLength(1);
    expect(screen.getByTestId("annotation-list-item")).toHaveTextContent("符號");
  });
});
