import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { PageAnnotations } from "@/features/annotations/PageAnnotations";
import type { AnnotationsApi, AnnotationSource } from "@/features/annotations/source";
import { strings } from "@/i18n";
import type { AnnotationId, DocumentId, Edit, PageAnnotation } from "@/ipc/generated/contract";

const PAGE = { widthPt: 600, heightPt: 800 };
const BOX = { top: 0, width: 600, height: 800 };

function makeSource(annotations: PageAnnotation[]): AnnotationSource {
  return {
    annotations: vi.fn().mockResolvedValue(annotations),
    loaded: () => annotations,
  };
}

function makeTextBoxApi(): AnnotationsApi {
  return {
    getPageAnnotations: vi.fn().mockResolvedValue([]),
    getFonts: vi.fn().mockResolvedValue([
      { id: 1, name: "Arial", family: "Arial", bold: false, italic: false, source: "installed" },
    ]),
    getTextBox: vi.fn().mockResolvedValue({
      text: "Note box",
      font: "Arial",
      style: { size: 14, color: { r: 0, g: 0, b: 0 }, align: "left" },
      viewOnly: false,
      overflow: false,
      lineStep: 1200,
    }),
    prepareTextBox: vi.fn(),
  };
}

describe("Callout annotations (B7-10)", () => {
  it("adds and removes a callout from a selected text box toolbar", async () => {
    const user = userEvent.setup();
    const edits: Edit[] = [];
    const plainBox: PageAnnotation = {
      id: 7 as AnnotationId,
      kind: "textBox",
      rect: { x0: 260, y0: 140, x1: 420, y1: 190 },
      color: null,
      text: "Note box",
      picture: null,
      lineEnds: null,
      shapeColor: null,
      shapeWidth: null,
      vertices: null,
      shapeCloudy: false,
      replies: [],
    };

    const { rerender } = render(
      <PageAnnotations
        source={makeSource([plainBox])}
        api={makeTextBoxApi()}
        doc={1 as DocumentId}
        index={0}
        page={PAGE}
        rotation={0}
        box={BOX}
        left={0}
        delayMs={0}
        chosen={7 as AnnotationId}
        onChoose={vi.fn()}
        onRelease={vi.fn()}
        onEdit={(edit) => edits.push(edit)}
      />,
    );

    const addBtn = await screen.findByRole("button", { name: "加上引線" });
    await waitFor(() => expect(addBtn).toBeEnabled());
    await user.click(addBtn);

    expect(edits).toHaveLength(1);
    expect(edits[0]).toMatchObject({
      kind: "setTextBoxCallout",
      page: 0,
      annotation: 7,
    });
    const addedCallout = (edits[0] as { callout?: { points: { x: number; y: number }[]; arrow: boolean } }).callout;
    expect(addedCallout?.arrow).toBe(true);
    expect(addedCallout?.points).toHaveLength(3);

    // Rerender as a callout text box and remove the callout.
    const calloutBox = {
      ...plainBox,
      callout: addedCallout,
    } as PageAnnotation;

    rerender(
      <PageAnnotations
        source={makeSource([calloutBox])}
        api={makeTextBoxApi()}
        doc={2 as DocumentId}
        index={0}
        page={PAGE}
        rotation={0}
        box={BOX}
        left={0}
        delayMs={0}
        chosen={7 as AnnotationId}
        onChoose={vi.fn()}
        onRelease={vi.fn()}
        onEdit={(edit) => edits.push(edit)}
      />,
    );

    const arrowBtn = await screen.findByRole("button", { name: "箭頭" });
    await waitFor(() => expect(arrowBtn).toBeEnabled());
    expect(arrowBtn).toHaveAttribute("aria-pressed", "true");
    await user.click(arrowBtn);

    expect(edits).toHaveLength(2);
    expect(edits[1]).toEqual({
      kind: "setTextBoxCallout",
      page: 0,
      annotation: 7,
      callout: { ...addedCallout, arrow: false },
    });

    const removeBtn = await screen.findByRole("button", { name: "拿掉引線" });
    await waitFor(() => expect(removeBtn).toBeEnabled());
    await user.click(removeBtn);

    expect(edits).toHaveLength(3);
    expect(edits[2]).toEqual({
      kind: "setTextBoxCallout",
      page: 0,
      annotation: 7,
      callout: null,
    });
  });

  it("drags callout tip and knee handles and moves them with keyboard arrow keys", async () => {
    const edits: Edit[] = [];
    const calloutBox = {
      id: 9 as AnnotationId,
      kind: "textBox",
      rect: { x0: 260, y0: 140, x1: 420, y1: 190 },
      color: null,
      text: "Pointer note",
      picture: null,
      lineEnds: null,
      shapeColor: null,
      shapeWidth: null,
      vertices: null,
      shapeCloudy: false,
      callout: {
        points: [
          { x: 100, y: 220 },
          { x: 220, y: 165 },
          { x: 260, y: 165 },
        ],
        arrow: true,
      },
    } as PageAnnotation;

    render(
      <PageAnnotations
        source={makeSource([calloutBox])}
        api={makeTextBoxApi()}
        doc={1 as DocumentId}
        index={0}
        page={PAGE}
        rotation={0}
        box={BOX}
        left={0}
        delayMs={0}
        chosen={9 as AnnotationId}
        onChoose={vi.fn()}
        onRelease={vi.fn()}
        onEdit={(edit) => edits.push(edit)}
      />,
    );

    const tipHandle = await screen.findByRole("button", { name: "圖說引線起點" });
    const kneeHandle = screen.getByRole("button", { name: "圖說引線轉折點" });

    // Drag tip by (+20, -15)
    fireEvent.pointerDown(tipHandle, { button: 0, pointerId: 1, clientX: 100, clientY: 220 });
    fireEvent.pointerMove(tipHandle, { pointerId: 1, clientX: 120, clientY: 205 });
    fireEvent.pointerUp(tipHandle, { pointerId: 1, clientX: 120, clientY: 205 });

    expect(edits).toHaveLength(1);
    expect(edits[0]).toMatchObject({
      kind: "setTextBoxCallout",
      page: 0,
      annotation: 9,
      callout: {
        points: [
          { x: 120, y: 205 },
          { x: 220, y: 165 },
          { x: 260, y: 165 },
        ],
        arrow: true,
      },
    });

    // Keyboard: Shift+ArrowDown moves knee by 10 pt
    kneeHandle.focus();
    fireEvent.keyDown(kneeHandle, { key: "ArrowDown", shiftKey: true });

    expect(edits).toHaveLength(2);
    expect(edits[1]).toMatchObject({
      kind: "setTextBoxCallout",
      page: 0,
      annotation: 9,
      callout: {
        points: [
          { x: 100, y: 220 },
          { x: 220, y: 175 },
          { x: 260, y: 175 },
        ],
        arrow: true,
      },
    });
    expect(strings.annotations.kind).toBeDefined();
  });
});
