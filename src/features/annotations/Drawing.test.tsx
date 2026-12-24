import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent, { PointerEventsCheckLevel } from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { PageDrawing } from "@/features/annotations/PageDrawing";
import { type AnnotationsApi } from "@/features/annotations/source";
import type { SignaturesApi } from "@/features/annotations/signaturesApi";
import type { LinksApi } from "@/features/links/source";
import { STAMP_HEIGHT_PT, STAMP_WIDTH_PT, SYMBOL_SIZE_PT, type Tool } from "@/features/annotations/tools";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { demoDocument } from "@/features/shell/demo";
import type { DocumentPermissions } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";
import type { Edit, PageAnnotation, PageLink, StampImageInfo } from "@/ipc/generated/contract";

const t = strings.annotations;

const drawing: PageAnnotation = {
  id: 8,
  kind: "ink",
  rect: { x0: 100, y0: 200, x1: 250, y1: 260 },
  color: null,
  text: null,
  picture: null,
  lineEnds: null,
  vertices: null,
  shapeCloudy: false,
  shapeColor: null,
  shapeWidth: null,
  replies: [],
};
const stamp: PageAnnotation = {
  id: 9,
  kind: "stamp",
  rect: { x0: 300, y0: 400, x1: 450, y1: 400 + STAMP_HEIGHT_PT },
  color: null,
  text: null,
  picture: null,
  lineEnds: null,
  vertices: null,
  shapeCloudy: false,
  shapeColor: null,
  shapeWidth: null,
  replies: [],
};

/** The pointer on page 1, `x` and `y` in page points: 4 / 3 CSS pixels each at 100%, from the layer's corner. */
const pointer = (x: number, y: number) => ({ pointerId: 1, button: 0, clientX: (x * 4) / 3, clientY: (y * 4) / 3 });

async function setup(
  permissions: DocumentPermissions = ALL_PERMISSIONS,
  onPage: PageAnnotation[] = [drawing, stamp],
  linksApi?: LinksApi,
  /** What the user's choice of a picture gives; `null`: the API cannot ask for one. */
  pick: (() => Promise<StampImageInfo | null>) | null = () => Promise.resolve(null),
  signaturesApi?: SignaturesApi,
) {
  const editing = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(() => Promise.resolve()),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  } satisfies EditingApi;
  const annotationsApi = {
    getPageAnnotations: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? onPage : [])),
    ...(pick ? { pickStampImage: vi.fn(pick) } : {}),
  } satisfies AnnotationsApi;
  render(
    <ReaderShell
      state={{ kind: "open", document: { ...demoDocument, doc: 5, permissions } }}
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      annotationsApi={annotationsApi}
      signaturesApi={signaturesApi}
      linksApi={linksApi}
    />,
  );
  const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
  await user.keyboard("{Control>}1{/Control}");
  const canvas = screen.getByRole("main");
  Object.defineProperty(canvas, "clientWidth", { configurable: true, value: 1000 });
  Object.defineProperty(canvas, "clientHeight", { configurable: true, value: 800 });
  act(() => canvas.dispatchEvent(new Event("scroll")));
  await waitFor(() => expect(annotationsApi.getPageAnnotations).toHaveBeenCalledWith(5, 0));
  await act(async () => {});
  const layer = () => document.querySelector<HTMLElement>('[data-page-drawing="1"]');
  const penButton = () => screen.getByRole("button", { name: t.pen });
  const stampButton = () => screen.getByRole("button", { name: t.stamp });
  return { annotationsApi, editing, layer, penButton, stampButton, user };
}

const lastEdit = (editing: { applyEdit: ReturnType<typeof vi.fn> }): Edit => editing.applyEdit.mock.calls.at(-1)![1] as Edit;

describe("drawing with the pen (B2-08)", () => {
  it("sends a stroke when the pointer is released, in the color and thickness chosen", async () => {
    const { editing, layer, penButton, user } = await setup();
    expect(layer()).toBeNull();
    await user.click(penButton());
    expect(penButton()).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.penOn);

    // Red and thick, chosen in the menu next to the button (it stays open for the second choice).
    await user.click(screen.getByRole("button", { name: t.penStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: t.inkColors.red }));
    await user.click(await screen.findByRole("menuitemradio", { name: t.inkWidths.thick }));
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("menu")).toBeNull());
    // The pen is still on: Esc only closed the menu.
    expect(layer()).not.toBeNull();

    fireEvent.pointerDown(layer()!, pointer(100, 100));
    // The line is drawn as it goes.
    fireEvent.pointerMove(layer()!, pointer(110, 100));
    expect(layer()!.querySelector("[data-stroke]")).not.toBeNull();
    fireEvent.pointerMove(layer()!, pointer(120, 112));
    expect(editing.applyEdit).not.toHaveBeenCalled();
    fireEvent.pointerUp(layer()!, pointer(130, 112));
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(lastEdit(editing)).toEqual({
      kind: "addInk",
      page: 0,
      strokes: [
        [
          { x: 100, y: 100 },
          { x: 110, y: 100 },
          { x: 120, y: 112 },
          { x: 130, y: 112 },
        ],
      ],
      color: "red",
      width: "thick",
    });
    // The pen stays on for the next stroke.
    expect(layer()).not.toBeNull();
    expect(layer()!.querySelector("[data-stroke]")).toBeNull();
  });

  it("makes a dot of a click that did not move, and nothing of a press that was cancelled", async () => {
    const { editing, layer, penButton, user } = await setup();
    await user.click(penButton());
    fireEvent.pointerDown(layer()!, pointer(200, 300));
    fireEvent.pointerUp(layer()!, pointer(200, 300));
    expect(lastEdit(editing)).toMatchObject({ kind: "addInk", strokes: [[{ x: 200, y: 300 }]] });

    editing.applyEdit.mockClear();
    fireEvent.pointerDown(layer()!, pointer(10, 10));
    fireEvent.pointerMove(layer()!, pointer(50, 50));
    fireEvent.pointerCancel(layer()!, pointer(50, 50));
    fireEvent.pointerUp(layer()!, pointer(60, 60));
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("keeps a line that leaves the page on the page's edge", async () => {
    const { editing, layer, penButton, user } = await setup();
    await user.click(penButton());
    fireEvent.pointerDown(layer()!, pointer(600, 100));
    fireEvent.pointerMove(layer()!, pointer(700, 100));
    fireEvent.pointerUp(layer()!, pointer(650, -40));
    expect(lastEdit(editing)).toMatchObject({
      kind: "addInk",
      strokes: [
        [
          { x: 600, y: 100 },
          { x: 612, y: 100 },
          { x: 612, y: 0 },
        ],
      ],
    });
  });

  it("is above the page's other layers, so that a link under the pen does not get the press", async () => {
    const link: PageLink = {
      id: { pageIndex: 0, index: 0 },
      rect: { x0: 72, y0: 100, x1: 300, y1: 122 },
      target: { kind: "page", pageIndex: 1, x: null, y: null },
    };
    const linksApi = {
      getPageLinks: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? [link] : [])),
      describeLink: vi.fn(),
      openLink: vi.fn(),
      describeOutlineLink: vi.fn(),
      openOutlineLink: vi.fn(),
      describeRemoteAddress: vi.fn(),
      openRemoteAddress: vi.fn(),
    } satisfies LinksApi;
    const { layer, penButton, user } = await setup(ALL_PERMISSIONS, [drawing, stamp], linksApi);
    await user.click(penButton());
    await waitFor(() => expect(document.querySelector('[data-page-links="1"]')).not.toBeNull());
    const links = document.querySelector('[data-page-links="1"]');
    // Later in the page is higher: the links come first.
    expect(layer()!.compareDocumentPosition(links!) & Node.DOCUMENT_POSITION_PRECEDING).toBeTruthy();
  });

  it("goes away with Esc or with its button, and not for an author who forbids annotating", async () => {
    const { layer, penButton, user } = await setup();
    await user.click(penButton());
    expect(layer()).not.toBeNull();
    await user.keyboard("{Escape}");
    expect(layer()).toBeNull();
    await user.click(penButton());
    await user.click(penButton());
    expect(layer()).toBeNull();
  });

  it("is not offered when the author forbids annotating (MVP-19)", async () => {
    const { layer, penButton, stampButton } = await setup({ ...ALL_PERMISSIONS, annotate: false });
    expect(penButton()).toBeDisabled();
    expect(stampButton()).toBeDisabled();
    expect(stampButton()).toHaveAttribute("title", t.notAllowed);
    expect(layer()).toBeNull();
  });
});

describe("putting a stamp down (B2-08)", () => {
  const choose = async (user: ReturnType<typeof userEvent.setup>, stampButton: () => HTMLElement, name: string) => {
    await user.click(stampButton());
    await user.click(await screen.findByRole("menuitem", { name }));
  };

  it("puts the stamp where the pointer is released, in its own shape, and is done", async () => {
    const { editing, layer, stampButton, user } = await setup();
    await choose(user, stampButton, t.stamps.approved);
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.placeStamp(t.stamps.approved));
    expect(layer()!.dataset.tool).toBe("stamp");

    fireEvent.pointerDown(layer()!, pointer(300, 200));
    expect(editing.applyEdit).not.toHaveBeenCalled();
    fireEvent.pointerUp(layer()!, pointer(300, 200));
    const edit = lastEdit(editing);
    expect(edit).toMatchObject({ kind: "addStamp", page: 0, stamp: "approved" });
    if (edit.kind !== "addStamp") throw new Error("a stamp");
    expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(300);
    expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(200);
    expect(edit.rect.x1 - edit.rect.x0).toBeCloseTo(STAMP_WIDTH_PT);
    expect(edit.rect.y1 - edit.rect.y0).toBeCloseTo(STAMP_HEIGHT_PT);
    // One stamp for one choice.
    expect(layer()).toBeNull();
  });

  it("leaves Enter to a form field on the page", async () => {
    const { editing, layer, stampButton, user } = await setup();
    await choose(user, stampButton, t.stamps.draft);
    const field = document.createElement("input");
    screen.getByRole("main").appendChild(field);
    field.focus();
    fireEvent.keyDown(field, { key: "Enter" });
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(layer()).not.toBeNull();
    field.remove();
  });

  it("puts it in the middle of the page with Enter, for those who cannot point, and Esc gives it up", async () => {
    const { editing, layer, stampButton, user } = await setup();
    await choose(user, stampButton, t.stamps.draft);
    await user.keyboard("{Escape}");
    expect(layer()).toBeNull();

    await choose(user, stampButton, t.stamps.draft);
    await user.keyboard("{Enter}");
    const edit = lastEdit(editing);
    expect(edit).toMatchObject({ kind: "addStamp", page: 0, stamp: "draft" });
    if (edit.kind !== "addStamp") throw new Error("a stamp");
    // A Letter page, 612 x 792 points.
    expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(306);
    expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(396);
    expect(layer()).toBeNull();
  });
});

describe("Enter with the link tool on (B6-03)", () => {
  const link: PageLink = {
    id: { pageIndex: 0, index: 0 },
    rect: { x0: 72, y0: 100, x1: 300, y1: 122 },
    target: { kind: "page", pageIndex: 1, x: null, y: null },
  };
  const linksApi = (onPage: PageLink = link) =>
    ({
      getPageLinks: vi.fn((_doc: number, page: number) => Promise.resolve(page === 0 ? [onPage] : [])),
      // Following a web link starts here (the confirmation waits for it): never answered.
      describeLink: vi.fn<LinksApi["describeLink"]>(() => new Promise(() => {})),
      openLink: vi.fn(),
      describeOutlineLink: vi.fn(),
      openOutlineLink: vi.fn(),
      describeRemoteAddress: vi.fn(),
      openRemoteAddress: vi.fn(),
    }) satisfies LinksApi;
  /** The page's own link, as the link layer shows it. */
  const linkOnPage = () => document.querySelector<HTMLElement>('[data-page-links="1"] [data-link]');
  const linkTool = () => screen.getByRole("button", { name: strings.links.tool });

  it("edits the link that has the focus, and the tool stays on (#890)", async () => {
    const { editing, user } = await setup(ALL_PERMISSIONS, [], linksApi());
    const tool = linkTool();
    await user.click(tool);
    expect(tool).toHaveAttribute("aria-pressed", "true");
    await waitFor(() => expect(linkOnPage()).not.toBeNull());
    act(() => linkOnPage()!.focus());

    await user.keyboard("{Enter}");

    // jsdom runs both keydown listeners before React renders, so without the fix the edit dialog
    // still wins here and only the tool going off shows the bug; the add dialog that the app
    // really showed is checked in the real app (tests/e2e/links-edit.spec.ts, step 6).
    expect(await screen.findByRole("dialog", { name: strings.links.editTitle })).toBeInTheDocument();
    // Not a new link in the middle of the page.
    expect(screen.queryByRole("dialog", { name: strings.links.addTitle })).toBeNull();
    expect(tool).toHaveAttribute("aria-pressed", "true");
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("still puts a new link in the middle of the page anywhere else on it", async () => {
    const { user } = await setup(ALL_PERMISSIONS, [], linksApi());
    const tool = linkTool();
    await user.click(tool);
    await waitFor(() => expect(linkOnPage()).not.toBeNull());
    act(() => screen.getByRole("main").focus());

    await user.keyboard("{Enter}");

    expect(await screen.findByRole("dialog", { name: strings.links.addTitle })).toBeInTheDocument();
    expect(tool).toHaveAttribute("aria-pressed", "false");
  });

  it("is left as it was with another tool: a stamp goes in the middle of the page, the link is not followed", async () => {
    // A web link: following it would ask the main process to describe it (a page link only jumps).
    const api = linksApi({ ...link, target: { kind: "uri", uri: "https://example.com/" } });
    const { editing, stampButton, user } = await setup(ALL_PERMISSIONS, [], api);
    await user.click(stampButton());
    await user.click(await screen.findByRole("menuitem", { name: t.stamps.draft }));
    await waitFor(() => expect(linkOnPage()).not.toBeNull());
    act(() => linkOnPage()!.focus());

    await user.keyboard("{Enter}");

    expect(lastEdit(editing)).toMatchObject({ kind: "addStamp", page: 0, stamp: "draft" });
    expect(api.describeLink).not.toHaveBeenCalled();
    expect(api.openLink).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("moving and resizing a drawing or a stamp (B2-08)", () => {
  /** Chooses the annotation by focusing its outline, as the keyboard does. */
  const choose = async (name: string) => {
    const outline = await screen.findByRole("button", { name });
    act(() => outline.focus());
    return outline;
  };
  const body = (id: number) => document.querySelector<HTMLElement>(`[data-move-resize="${id}"]`)!;

  it("moves with the pointer, as far as it went", async () => {
    const { editing } = await setup();
    await choose(t.kind.ink);
    // jsdom (31.1 and later) treats only the mouse, pointer 1, as active: setPointerCapture throws for any other id.
    // 30 by 15 CSS pixels at 100% are 22.5 by 11.25 points.
    fireEvent.pointerDown(body(8), { pointerId: 1, button: 0, clientX: 200, clientY: 300 });
    fireEvent.pointerMove(body(8), { pointerId: 1, clientX: 230, clientY: 315 });
    expect(document.querySelector("[data-move-preview]")).not.toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
    fireEvent.pointerUp(body(8), { pointerId: 1, clientX: 230, clientY: 315 });
    const edit = lastEdit(editing);
    expect(edit).toMatchObject({ kind: "setAnnotationRect", page: 0, annotation: 8 });
    if (edit.kind !== "setAnnotationRect") throw new Error("a rectangle");
    expect(edit.rect.x0).toBeCloseTo(100 + 22.5);
    expect(edit.rect.y0).toBeCloseTo(200 + 11.25);
    expect(edit.rect.x1 - edit.rect.x0).toBeCloseTo(150);
    expect(document.querySelector("[data-move-preview]")).toBeNull();
  });

  it("is not sent when it did not move", async () => {
    const { editing } = await setup();
    await choose(t.kind.ink);
    fireEvent.pointerDown(body(8), { pointerId: 1, button: 0, clientX: 200, clientY: 300 });
    fireEvent.pointerUp(body(8), { pointerId: 1, clientX: 200, clientY: 300 });
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("resizes a drawing freely by any handle", async () => {
    const { editing } = await setup();
    await choose(t.kind.ink);
    expect([...body(8).querySelectorAll("[data-handle]")].map((handle) => handle.getAttribute("data-handle")).sort()).toEqual(
      ["e", "n", "ne", "nw", "s", "se", "sw", "w"],
    );
    const east = body(8).querySelector("[data-handle=e]")!;
    fireEvent.pointerDown(east, { pointerId: 1, button: 0, clientX: 400, clientY: 300 });
    fireEvent.pointerMove(body(8), { pointerId: 1, clientX: 460, clientY: 340 });
    fireEvent.pointerUp(body(8), { pointerId: 1, clientX: 460, clientY: 340 });
    const edit = lastEdit(editing);
    if (edit.kind !== "setAnnotationRect") throw new Error("a rectangle");
    // 60 CSS pixels wider (45 points), as high as it was.
    expect(edit.rect.x1 - edit.rect.x0).toBeCloseTo(150 + 45);
    expect(edit.rect.y1 - edit.rect.y0).toBeCloseTo(60);
    expect(edit.rect.x0).toBeCloseTo(100);
  });

  it("resizes a stamp by its corners only, keeping its shape", async () => {
    const { editing } = await setup();
    await choose(t.kind.stamp);
    expect([...body(9).querySelectorAll("[data-handle]")].map((handle) => handle.getAttribute("data-handle")).sort()).toEqual(
      ["ne", "nw", "se", "sw"],
    );
    const corner = body(9).querySelector("[data-handle=se]")!;
    fireEvent.pointerDown(corner, { pointerId: 1, button: 0, clientX: 600, clientY: 540 });
    fireEvent.pointerMove(body(9), { pointerId: 1, clientX: 700, clientY: 545 });
    fireEvent.pointerUp(body(9), { pointerId: 1, clientX: 700, clientY: 545 });
    const edit = lastEdit(editing);
    if (edit.kind !== "setAnnotationRect") throw new Error("a rectangle");
    const width = edit.rect.x1 - edit.rect.x0;
    const height = edit.rect.y1 - edit.rect.y0;
    expect(width / height).toBeCloseTo(STAMP_WIDTH_PT / STAMP_HEIGHT_PT);
    expect(width).toBeGreaterThan(STAMP_WIDTH_PT);
    // The corner opposite the one dragged stays.
    expect(edit.rect.x0).toBeCloseTo(300);
    expect(edit.rect.y0).toBeCloseTo(400);
  });

  it("moves a point with an arrow key, ten with Shift, the way the arrow points", async () => {
    const { editing } = await setup();
    const outline = await choose(t.kind.stamp);
    // The way to move it is said to those who cannot see the page.
    expect(outline).toHaveAccessibleDescription(t.moveHint);
    fireEvent.keyDown(outline, { key: "ArrowRight" });
    let edit = lastEdit(editing);
    if (edit.kind !== "setAnnotationRect") throw new Error("a rectangle");
    expect(edit.rect.x0).toBeCloseTo(301);
    expect(edit.rect.y0).toBeCloseTo(400);
    fireEvent.keyDown(outline, { key: "ArrowUp", shiftKey: true });
    edit = lastEdit(editing);
    if (edit.kind !== "setAnnotationRect") throw new Error("a rectangle");
    expect(edit.rect.y0).toBeCloseTo(390);
    expect(edit).toMatchObject({ annotation: 9, page: 0 });
    // A held key does not repeat: the document must have taken the edit before the next one.
    const sent = editing.applyEdit.mock.calls.length;
    fireEvent.keyDown(outline, { key: "ArrowLeft", repeat: true });
    expect(editing.applyEdit).toHaveBeenCalledTimes(sent);
  });

  it("has no handles on what is not a drawing or a stamp, nor when the author forbids annotating", async () => {
    const note: PageAnnotation = {
      id: 5,
      kind: "note",
      rect: { x0: 10, y0: 10, x1: 30, y1: 30 },
      color: null,
      text: "n",
      picture: null,
      lineEnds: null,
      vertices: null,
      shapeCloudy: false,
      shapeColor: null,
      shapeWidth: null,
      replies: [],
    };
    await setup(ALL_PERMISSIONS, [note]);
    act(() => screen.getByRole("button", { name: new RegExp(`^${t.noteSaying("n")}$`) }).focus());
    expect(document.querySelector("[data-move-resize]")).toBeNull();
    expect(screen.getByRole("button", { name: new RegExp(`^${t.noteSaying("n")}$`) })).not.toHaveAccessibleDescription(
      t.moveHint,
    );
  });

  it("can only be looked at when the author forbids annotating (MVP-19)", async () => {
    await setup({ ...ALL_PERMISSIONS, annotate: false });
    await choose(t.kind.ink);
    expect(document.querySelector("[data-move-resize]")).toBeNull();
    expect(within(screen.getByRole("toolbar", { name: t.kind.ink })).getByRole("button", { name: t.delete })).toBeDisabled();
  });
});

describe("drawing on a page that is zoomed and turned (B2-08)", () => {
  it("puts the points and the stamp where the pointer is on the page, not on the screen", async () => {
    const { editing, layer, penButton, stampButton, user } = await setup();
    await user.click(screen.getByRole("button", { name: strings.toolbar.zoomIn }));
    // A quarter turn clockwise: the page's top left corner is at the top right of the screen.
    await user.click(screen.getByRole("button", { name: strings.toolbar.rotateCw }));
    await user.click(penButton());
    // The screen shows the page 792 points wide now, and larger than 100%.
    const scale = parseFloat(layer()!.style.width) / 792;
    expect(scale).toBeGreaterThan(4 / 3);
    const at = (across: number, down: number) => ({
      pointerId: 1,
      button: 0,
      clientX: across * scale,
      clientY: down * scale,
    });

    // Moving right on the screen is moving up the page, along its left edge (x 50).
    fireEvent.pointerDown(layer()!, at(100, 50));
    fireEvent.pointerMove(layer()!, at(200, 50));
    fireEvent.pointerUp(layer()!, at(300, 50));
    expect(lastEdit(editing)).toMatchObject({
      kind: "addInk",
      strokes: [
        [
          { x: 50, y: 692 },
          { x: 50, y: 592 },
          { x: 50, y: 492 },
        ],
      ],
    });
    // The line is as thick on the screen as on the page: 2.5 points, at this zoom.
    fireEvent.pointerDown(layer()!, at(100, 100));
    expect(parseFloat(layer()!.querySelector("[data-stroke]")!.getAttribute("stroke-width")!)).toBeCloseTo(2.5 * scale);
    fireEvent.pointerCancel(layer()!, at(100, 100));

    // And a stamp: its middle is where the pointer was released, the stamp turned with the page.
    await user.click(stampButton());
    await user.click(await screen.findByRole("menuitem", { name: t.stamps.draft }));
    fireEvent.pointerDown(layer()!, at(400, 300));
    fireEvent.pointerUp(layer()!, at(400, 300));
    const edit = lastEdit(editing);
    if (edit.kind !== "addStamp") throw new Error("a stamp");
    expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(300);
    expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(392);
    expect(edit.rect.x1 - edit.rect.x0).toBeCloseTo(STAMP_WIDTH_PT);
  });
});

describe("a picture of the user's own as a stamp (B2-08)", () => {
  const picture: StampImageInfo = { image: 4, width: 64, height: 32 };
  const choose = async (user: ReturnType<typeof userEvent.setup>, stampButton: () => HTMLElement) => {
    await user.click(stampButton());
    await user.click(await screen.findByRole("menuitem", { name: t.pickPicture }));
  };

  it("asks for the picture, and puts it down where the pointer is released, in its own shape", async () => {
    const { annotationsApi, editing, layer, stampButton, user } = await setup(
      ALL_PERMISSIONS,
      [drawing, stamp],
      undefined,
      () => Promise.resolve(picture),
    );
    await choose(user, stampButton);
    expect(annotationsApi.pickStampImage).toHaveBeenCalledWith(5);
    await waitFor(() => expect(layer()).not.toBeNull());
    expect(layer()!.dataset.tool).toBe("picture");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.placePicture);

    fireEvent.pointerDown(layer()!, pointer(300, 200));
    fireEvent.pointerUp(layer()!, pointer(300, 200));
    const edit = lastEdit(editing);
    expect(edit).toMatchObject({ kind: "addImageStamp", page: 0, image: 4 });
    if (edit.kind !== "addImageStamp") throw new Error("a picture stamp");
    // 64 : 32 pixels, the longer side 150 points; the pointer is in the middle of it.
    expect(edit.rect.x1 - edit.rect.x0).toBeCloseTo(150);
    expect(edit.rect.y1 - edit.rect.y0).toBeCloseTo(75);
    expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(300);
    expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(200);
    // One stamp for one choice.
    expect(layer()).toBeNull();
  });

  it("puts it in the middle of the page with Enter, and nothing happens when the dialog is closed", async () => {
    const { editing, layer, stampButton, user } = await setup(ALL_PERMISSIONS, [], undefined, () =>
      Promise.resolve(picture),
    );
    await choose(user, stampButton);
    await waitFor(() => expect(layer()).not.toBeNull());
    await user.keyboard("{Enter}");
    const edit = lastEdit(editing);
    if (edit.kind !== "addImageStamp") throw new Error("a picture stamp");
    expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(306);
    expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(396);
    expect(layer()).toBeNull();
  });

  it("does nothing when the user closes the dialog", async () => {
    const { annotationsApi, layer, stampButton, user } = await setup();
    await choose(user, stampButton);
    await waitFor(() => expect(annotationsApi.pickStampImage).toHaveBeenCalled());
    await act(async () => {});
    expect(layer()).toBeNull();
    expect(screen.getByRole("contentinfo")).not.toHaveTextContent(t.placePicture);
  });

  it("says why a picture cannot be used", async () => {
    const asked = [
      [{ code: "limitExceeded", message: "" }, t.tooManyPictures],
      [{ code: "tooLarge", message: "" }, t.pictureTooLarge],
      [{ code: "invalidArgument", message: "" }, t.pictureFailed],
    ] as const;
    for (const [error, hint] of asked) {
      const { layer, stampButton, user } = await setup(ALL_PERMISSIONS, [], undefined, () => Promise.reject(error));
      await choose(user, stampButton);
      await waitFor(() => expect(screen.getByRole("contentinfo")).toHaveTextContent(hint));
      expect(layer()).toBeNull();
      cleanup();
    }
  });

  it("is not in the menu when the API cannot ask for one", async () => {
    const { stampButton, user } = await setup(ALL_PERMISSIONS, [], undefined, null);
    await user.click(stampButton());
    expect(await screen.findByRole("menuitem", { name: t.pickPicture })).toHaveAttribute("aria-disabled", "true");
  });
});

describe("the shape tool (B4-05)", () => {
  it("draws a rectangle with drag and sends Edit::AddShape", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    const shapeButton = screen.getByRole("button", { name: new RegExp(`^${t.shape}（`) });
    await user.click(shapeButton);

    expect(layer()).not.toBeNull();

    // Drag from (100, 100) to (200, 180)
    fireEvent.pointerDown(layer()!, pointer(100, 100));
    fireEvent.pointerMove(layer()!, pointer(200, 180));
    fireEvent.pointerUp(layer()!, pointer(200, 180));

    expect(editing.applyEdit).toHaveBeenCalled();
    const edit = lastEdit(editing);
    expect(edit).toMatchObject({
      kind: "addShape",
      page: 0,
      shape: {
        kind: "rectangle",
      },
    });
  });

  it("draws a square with Shift held during drag", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    const shapeButton = screen.getByRole("button", { name: new RegExp(`^${t.shape}（`) });
    await user.click(shapeButton);

    expect(layer()).not.toBeNull();
    // Drag from (100, 100) to (200, 150) with shiftKey: true
    fireEvent.pointerDown(layer()!, { ...pointer(100, 100), shiftKey: true });
    fireEvent.pointerMove(layer()!, { ...pointer(200, 150), shiftKey: true });
    fireEvent.pointerUp(layer()!, { ...pointer(200, 150), shiftKey: true });

    const edit = lastEdit(editing);
    if (edit.kind !== "addShape" || edit.shape.kind !== "rectangle") throw new Error("not a rectangle shape");
    const width = edit.shape.rect.x1 - edit.shape.rect.x0;
    const height = edit.shape.rect.y1 - edit.shape.rect.y0;
    expect(width).toBeCloseTo(height, 1);
  });

  it("draws a polygon with clicks and double-click, and cancels on Esc", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: "多邊形" }));
    await user.keyboard("{Escape}");

    expect(layer()).not.toBeNull();
    // Click 3 vertices, then double-click to finish
    for (const [x, y] of [
      [100, 100],
      [200, 100],
      [150, 180],
    ] as const) {
      fireEvent.pointerDown(layer()!, pointer(x, y));
      fireEvent.pointerUp(layer()!, pointer(x, y));
      fireEvent.click(layer()!, pointer(x, y));
    }
    fireEvent.dblClick(layer()!, pointer(150, 180));

    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(lastEdit(editing)).toMatchObject({
      kind: "addShape",
      page: 0,
      shape: {
        kind: "polygon",
        vertices: [
          { x: 100, y: 100 },
          { x: 200, y: 100 },
          { x: 150, y: 180 },
        ],
      },
    });

    // Cancelling an in-progress polygon with Esc discards vertices without emitting AddShape
    editing.applyEdit.mockClear();
    fireEvent.pointerDown(layer()!, pointer(50, 50));
    fireEvent.pointerUp(layer()!, pointer(50, 50));
    fireEvent.click(layer()!, pointer(50, 50));
    fireEvent.pointerDown(layer()!, pointer(90, 50));
    fireEvent.pointerUp(layer()!, pointer(90, 50));
    fireEvent.click(layer()!, pointer(90, 50));
    await user.keyboard("{Escape}");
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it("draws a polyline with Shift 45 degree constraint and finishes on Enter", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: "折線" }));
    await user.keyboard("{Escape}");

    expect(layer()).not.toBeNull();
    fireEvent.pointerDown(layer()!, pointer(100, 100));
    fireEvent.pointerUp(layer()!, pointer(100, 100));
    fireEvent.click(layer()!, pointer(100, 100));

    // Near-horizontal segment locked with Shift
    fireEvent.pointerDown(layer()!, { ...pointer(200, 106), shiftKey: true });
    fireEvent.pointerUp(layer()!, { ...pointer(200, 106), shiftKey: true });
    fireEvent.click(layer()!, { ...pointer(200, 106), shiftKey: true });

    await user.keyboard("{Enter}");

    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    const edit = lastEdit(editing) as unknown as {
      kind: string;
      shape: { kind: string; vertices: { x: number; y: number }[] };
    };
    expect(edit.kind).toBe("addShape");
    expect(edit.shape.kind).toBe("polyLine");
    expect(edit.shape.vertices).toHaveLength(2);
    expect(edit.shape.vertices[0]).toEqual({ x: 100, y: 100 });
    expect(edit.shape.vertices[1]!.y).toBeCloseTo(100, 1);
  });

  it("draws a 3-vertex polygon with the keyboard and announces placed vertices (#785)", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: t.shapeKinds.polygon }));
    await user.keyboard("{Escape}");

    expect(layer()).not.toBeNull();
    // Enter starts keyboard cursor at page center (306, 396 on Letter 612x792)
    await user.keyboard("{Enter}");
    expect(layer()!.querySelector("[data-poly-cursor]")).not.toBeNull();

    // Place vertex 1 at center
    await user.keyboard(" ");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.polygonVertexPlaced(1));

    // Move +21 pt right (2x Shift+ArrowRight + 1x ArrowRight), place vertex 2
    await user.keyboard("{Shift>}{ArrowRight}{ArrowRight}{/Shift}{ArrowRight}");
    await user.keyboard(" ");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.polygonVertexPlaced(2));

    // Move +20 pt down and -1 pt left (Shift does NOT snap to 45° for keyboard), place vertex 3
    await user.keyboard("{Shift>}{ArrowDown}{ArrowDown}{/Shift}{ArrowLeft}");
    await user.keyboard(" ");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.polygonVertexPlaced(3));

    // Enter finishes and emits addShape with exact coordinates
    await user.keyboard("{Enter}");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(lastEdit(editing)).toEqual({
      kind: "addShape",
      page: 0,
      color: "black",
      width: "medium",
      shape: {
        kind: "polygon",
        cloudy: false,
        vertices: [
          { x: 306, y: 396 },
          { x: 327, y: 396 },
          { x: 326, y: 416 },
        ],
      },
    });
    expect(layer()).not.toBeNull();
    expect(layer()!.querySelector("[data-poly-cursor]")).toBeNull();
  });

  it("removes the last vertex with Backspace and cancels keyboard drawing with Esc (#785)", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: t.shapeKinds.polygon }));
    await user.keyboard("{Escape}");

    // Backspace removes the last vertex before finishing
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    await user.keyboard("{Shift>}{ArrowRight}{/Shift}");
    await user.keyboard(" ");
    await user.keyboard("{Shift>}{ArrowDown}{/Shift}");
    await user.keyboard(" ");
    await user.keyboard("{Backspace}");
    expect(screen.getByRole("contentinfo")).toHaveTextContent(t.polygonVertexRemoved(2));
    await user.keyboard("{Shift>}{ArrowLeft}{ArrowLeft}{/Shift}");
    await user.keyboard(" ");
    await user.keyboard("{Enter}");
    expect(editing.applyEdit).toHaveBeenCalledTimes(1);
    expect(lastEdit(editing)).toMatchObject({
      kind: "addShape",
      shape: {
        kind: "polygon",
        vertices: [
          { x: 306, y: 396 },
          { x: 316, y: 396 },
          { x: 296, y: 406 },
        ],
      },
    });

    // Esc cancels in-progress drawing without submitting; tool stays open until second Esc
    editing.applyEdit.mockClear();
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    await user.keyboard("{Shift>}{ArrowRight}{/Shift}");
    await user.keyboard(" ");
    await user.keyboard("{Escape}");
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(layer()).not.toBeNull();
    expect(layer()!.querySelector("[data-poly-cursor]")).toBeNull();
    await user.keyboard("{Escape}");
    expect(layer()).toBeNull();
  });

  it("draws a polyline with the keyboard and clamps the cursor within page bounds (#785)", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    await user.click(await screen.findByRole("menuitemradio", { name: t.shapeKinds.polyLine }));
    await user.keyboard("{Escape}");

    expect(layer()).not.toBeNull();
    await user.keyboard("{Enter}");
    await user.keyboard(" ");
    await user.keyboard(`{Shift>}${"{ArrowLeft}".repeat(35)}{/Shift}`);
    await user.keyboard(" ");
    await user.keyboard("{Enter}");
    expect(lastEdit(editing)).toEqual({
      kind: "addShape",
      page: 0,
      color: "black",
      width: "medium",
      shape: {
        kind: "polyLine",
        vertices: [
          { x: 306, y: 396 },
          { x: 0, y: 396 },
        ],
      },
    });
  });

  it("does not open a keyboard cursor on the current page when finishing a mouse polygon on another page (#797)", async () => {
    const tool: Tool = {
      kind: "shape",
      shapeKind: "polygon",
      color: "black",
      width: "medium",
      cloudy: false,
    };
    const pageSize = { widthPt: 612, heightPt: 792 };
    const box = { top: 0, width: 816, height: 1056 };
    const onShape = vi.fn();
    const onStatus = vi.fn();
    const onStroke = vi.fn();
    const onPlace = vi.fn();

    render(
      <div data-region="canvas" tabIndex={-1}>
        <PageDrawing
          tool={tool}
          index={0}
          page={pageSize}
          rotation={0}
          box={box}
          left={0}
          isCurrentPage={false}
          onStatus={onStatus}
          onStroke={onStroke}
          onPlace={onPlace}
          onShape={onShape}
        />
        <PageDrawing
          tool={tool}
          index={1}
          page={pageSize}
          rotation={0}
          box={box}
          left={0}
          isCurrentPage={true}
          onStatus={onStatus}
          onStroke={onStroke}
          onPlace={onPlace}
          onShape={onShape}
        />
      </div>,
    );

    const user = userEvent.setup({ pointerEventsCheck: PointerEventsCheckLevel.Never });
    const page1 = document.querySelector<HTMLElement>('[data-page-drawing="1"]')!;
    const page2 = document.querySelector<HTMLElement>('[data-page-drawing="2"]')!;

    for (const [x, y] of [
      [100, 100],
      [200, 100],
      [150, 180],
    ] as const) {
      fireEvent.pointerDown(page1, pointer(x, y));
      fireEvent.pointerUp(page1, pointer(x, y));
      fireEvent.click(page1, pointer(x, y));
    }

    await user.keyboard("{Enter}");

    expect(onShape).toHaveBeenCalledTimes(1);
    expect(onShape).toHaveBeenCalledWith(
      0,
      {
        kind: "polygon",
        cloudy: false,
        vertices: [
          { x: 100, y: 100 },
          { x: 200, y: 100 },
          { x: 150, y: 180 },
        ],
      },
      "black",
      "medium",
    );
    expect(page2.querySelector("[data-poly-cursor]")).toBeNull();
    expect(onStatus).not.toHaveBeenCalledWith(t.polygonCursorStarted);

    // Once page 1 finishes, Enter starts the keyboard cursor on the current page again.
    await user.keyboard("{Enter}");
    expect(page2.querySelector("[data-poly-cursor]")).not.toBeNull();
    expect(onStatus).toHaveBeenCalledWith(t.polygonCursorStarted);
  });

  it("offers cloudy border toggle only for rectangle and polygon before drawing", async () => {
    const { editing, layer, user } = await setup(ALL_PERMISSIONS, []);
    await user.click(screen.getByRole("button", { name: t.shapeStyle }));
    const cloudyItem = await screen.findByRole("menuitemcheckbox", { name: "雲形邊框" });
    await user.click(cloudyItem);

    // Non-cloudy kinds hide the option
    await user.click(await screen.findByRole("menuitemradio", { name: t.shapeKinds.ellipse }));
    expect(screen.queryByRole("menuitemcheckbox", { name: "雲形邊框" })).toBeNull();

    // Switch back to rectangle: cloudy state is remembered or toggleable and sent on draw
    await user.click(await screen.findByRole("menuitemradio", { name: t.shapeKinds.rectangle }));
    const rectCloudy = await screen.findByRole("menuitemcheckbox", { name: "雲形邊框" });
    if (rectCloudy.getAttribute("aria-checked") !== "true") {
      await user.click(rectCloudy);
    }
    await user.keyboard("{Escape}");

    fireEvent.pointerDown(layer()!, pointer(100, 100));
    fireEvent.pointerMove(layer()!, pointer(200, 180));
    fireEvent.pointerUp(layer()!, pointer(200, 180));
    expect(lastEdit(editing)).toMatchObject({
      kind: "addShape",
      shape: { kind: "rectangle", cloudy: true },
    });
  });

  describe("reusable signatures menu item (B6-02)", () => {
    it("disables '簽名…' menuitem when signaturesApi is not provided", async () => {
      const { stampButton, user } = await setup(ALL_PERMISSIONS);
      await user.click(stampButton());
      expect(await screen.findByRole("menuitem", { name: t.signature })).toHaveAttribute("aria-disabled", "true");
    });

    it("opens signatures dialog when '簽名…' is clicked with signaturesApi provided", async () => {
      const mockSignaturesApi: SignaturesApi = {
        getSignatureImages: vi.fn().mockResolvedValue([]),
        getSignatureImagePng: vi.fn().mockResolvedValue([]),
        addSignatureImage: vi.fn().mockResolvedValue([]),
        importSignatureImage: vi.fn().mockResolvedValue([]),
        removeSignatureImage: vi.fn().mockResolvedValue([]),
        removeAllSignatureImages: vi.fn().mockResolvedValue([]),
        prepareSignatureStamp: vi.fn().mockResolvedValue({ id: 1, width: 100, height: 50, png: [] }),
      };
      const { stampButton, user } = await setup(ALL_PERMISSIONS, [drawing, stamp], undefined, undefined, mockSignaturesApi);
      await user.click(stampButton());
      const item = await screen.findByRole("menuitem", { name: t.signature });
      expect(item).not.toHaveAttribute("aria-disabled", "true");
      await user.click(item);
      expect(await screen.findByRole("dialog", { name: strings.savedSignatures.dialogTitle })).toBeInTheDocument();
    });
  });
});

describe("fill-and-sign symbols in the stamp menu (B9-01)", () => {
    const chooseSymbol = async (
      user: ReturnType<typeof userEvent.setup>,
      stampButton: () => HTMLElement,
      label: string,
    ) => {
      await user.click(stampButton());
      await user.click(await screen.findByRole("menuitem", { name: label }));
    };

    it("places check, cross, and dot at 16x16 pt on click, following the pen's current color", async () => {
      const { editing, layer, stampButton, user } = await setup();

      // Default pen color is black.
      await chooseSymbol(user, stampButton, t.symbols.check);
      expect(screen.getByRole("contentinfo")).toHaveTextContent(t.placeSymbol(t.symbols.check));
      expect(layer()!.dataset.tool).toBe("symbol");

      fireEvent.pointerDown(layer()!, pointer(200, 150));
      fireEvent.pointerUp(layer()!, pointer(200, 150));
      const checkEdit = lastEdit(editing);
      expect(checkEdit).toMatchObject({ kind: "addSymbol", page: 0, symbol: "check", color: "black" });
      if (checkEdit.kind !== "addSymbol") throw new Error("expected addSymbol");
      expect(checkEdit.rect.x1 - checkEdit.rect.x0).toBeCloseTo(SYMBOL_SIZE_PT);
      expect(checkEdit.rect.y1 - checkEdit.rect.y0).toBeCloseTo(SYMBOL_SIZE_PT);
      expect((checkEdit.rect.x0 + checkEdit.rect.x1) / 2).toBeCloseTo(200);
      expect((checkEdit.rect.y0 + checkEdit.rect.y1) / 2).toBeCloseTo(150);
      expect(layer()).toBeNull();

      // Switch pen color to red, then choose cross.
      await user.click(screen.getByRole("button", { name: t.penStyle }));
      await user.click(await screen.findByRole("menuitemradio", { name: t.inkColors.red }));
      await user.keyboard("{Escape}");

      await chooseSymbol(user, stampButton, t.symbols.cross);
      fireEvent.pointerDown(layer()!, pointer(250, 220));
      fireEvent.pointerUp(layer()!, pointer(250, 220));
      expect(lastEdit(editing)).toMatchObject({ kind: "addSymbol", page: 0, symbol: "cross", color: "red" });

      // Changing pen color while symbol tool is already active also updates the placed color.
      await chooseSymbol(user, stampButton, t.symbols.dot);
      await user.click(screen.getByRole("button", { name: t.penStyle }));
      await user.click(await screen.findByRole("menuitemradio", { name: t.inkColors.blue }));
      await user.keyboard("{Escape}");
      fireEvent.pointerDown(layer()!, pointer(300, 300));
      fireEvent.pointerUp(layer()!, pointer(300, 300));
      expect(lastEdit(editing)).toMatchObject({ kind: "addSymbol", page: 0, symbol: "dot", color: "blue" });
    });

    it("cancels with Esc and places at page center with Enter", async () => {
      const { editing, layer, stampButton, user } = await setup();

      await chooseSymbol(user, stampButton, t.symbols.check);
      await user.keyboard("{Escape}");
      expect(layer()).toBeNull();
      expect(editing.applyEdit).not.toHaveBeenCalled();

      await chooseSymbol(user, stampButton, t.symbols.dot);
      await user.keyboard("{Enter}");
      const edit = lastEdit(editing);
      expect(edit).toMatchObject({ kind: "addSymbol", page: 0, symbol: "dot", color: "black" });
      if (edit.kind !== "addSymbol") throw new Error("expected addSymbol");
      expect((edit.rect.x0 + edit.rect.x1) / 2).toBeCloseTo(306);
      expect((edit.rect.y0 + edit.rect.y1) / 2).toBeCloseTo(396);
      expect(layer()).toBeNull();
    });

    it("supports selecting, moving, corner-resizing, and deleting a placed symbol", async () => {
      const placedSymbol: PageAnnotation = {
        id: 21,
        kind: "symbol",
        rect: { x0: 100, y0: 100, x1: 116, y1: 116 },
        color: null,
        text: null,
        picture: null,
        symbol: "check",
        symbolColor: "green",
        lineEnds: null,
        vertices: null,
        shapeCloudy: false,
        shapeColor: null,
        shapeWidth: null,
        replies: [],
      };
      const { editing } = await setup(ALL_PERMISSIONS, [placedSymbol]);
      const outline = await screen.findByRole("button", { name: t.symbols.check });
      act(() => outline.focus());

      const body = document.querySelector<HTMLElement>('[data-move-resize="21"]')!;
      expect([...body.querySelectorAll("[data-handle]")].map((h) => h.getAttribute("data-handle")).sort()).toEqual([
        "ne",
        "nw",
        "se",
        "sw",
      ]);

      fireEvent.keyDown(outline, { key: "ArrowRight", shiftKey: true });
      const moveEdit = lastEdit(editing);
      expect(moveEdit).toMatchObject({ kind: "setAnnotationRect", page: 0, annotation: 21 });
      if (moveEdit.kind !== "setAnnotationRect") throw new Error("expected setAnnotationRect");
      expect(moveEdit.rect.x0).toBeCloseTo(110);
      expect(moveEdit.rect.y0).toBeCloseTo(100);
      expect(moveEdit.rect.x1).toBeCloseTo(126);
      expect(moveEdit.rect.y1).toBeCloseTo(116);

      fireEvent.keyDown(outline, { key: "Delete" });
      expect(lastEdit(editing)).toMatchObject({
        kind: "deleteAnnotation",
        page: 0,
        annotation: 21,
      });
    });
  });

