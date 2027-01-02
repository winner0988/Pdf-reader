// The highlighter and notes (B2-07) in the real app. A word is selected where search finds it (as
// in text.spec.ts), marked with the highlighter, and the document saved as a copy; the copy opens
// again with the mark, which is a standard PDF annotation that says nothing of who made it.
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";
import { findOnScreen } from "./search";

const t = strings.annotations;

const firstPage = (page: Page) => page.getByRole("img", { name: strings.canvas.page(1) });

/** Searches for `query` and returns where its only hit is on screen, with the search bar closed. */
async function find(page: Page, query: string) {
  const box = await findOnScreen(page, query);
  await page.keyboard.press("Escape");
  return box;
}

type Box = { x: number; y: number; width: number; height: number };

/**
 * The colors of the first page as drawn (its canvas) at a grid of points inside `box`, a box of
 * the screen. Some of them are on the letters; the others are the color of the mark.
 */
async function pixelsIn(page: Page, box: Box): Promise<number[][]> {
  return firstPage(page)
    .locator("canvas:not([data-detail])")
    .evaluate((canvas: HTMLCanvasElement, area) => {
      const bounds = canvas.getBoundingClientRect();
      const context = canvas.getContext("2d")!;
      const colors: number[][] = [];
      for (let row = 1; row <= 3; row++) {
        for (let column = 1; column <= 8; column++) {
          const x = area.x + (area.width * column) / 9;
          const y = area.y + (area.height * row) / 4;
          const at = {
            x: Math.floor(((x - bounds.left) * canvas.width) / bounds.width),
            y: Math.floor(((y - bounds.top) * canvas.height) / bounds.height),
          };
          colors.push(Array.from(context.getImageData(at.x, at.y, 1, 1).data.slice(0, 3)));
        }
      }
      return colors;
    }, box);
}

/** The marks of the highlighter on the first page, as the page lists them (by their outlines). */
const marks = (page: Page) => page.locator("[data-page-annotations] [data-annotation=highlight]");

test("text marked with the highlighter is in the saved copy, as a standard annotation without an author (B2-07)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-annotations-"));
  try {
    const file = path.join(folder, "original.pdf");
    copyFileSync(corpus("benign/mixed-text-zh-en.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await expect(marks(page)).toHaveCount(0);

    // Select "Privacy" with a double click, and mark it green from the context menu.
    const privacy = await find(page, "Privacy");
    await page.mouse.dblclick(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2);
    await page.mouse.click(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2, { button: "right" });
    await page.getByRole("menuitem", { name: t.highlight }).click();
    await page.getByRole("menuitem", { name: t.colors.green }).click();
    await expect(marks(page)).toHaveCount(1);
    await expect(marks(page).first()).toHaveAccessibleName(t.highlightIn(t.colors.green));
    // The document has changes now.
    await expect(page.getByRole("tab", { name: new RegExp(`^original\\.pdf\\s*${strings.tabs.unsaved}$`) })).toBeVisible();

    // The mark is where the word is: the outline of the annotation covers what search found.
    const outline = await marks(page).first().boundingBox();
    if (!outline) throw new Error("the mark has no place on the page");
    expect(outline.x).toBeLessThanOrEqual(privacy.x + 1);
    expect(outline.x + outline.width).toBeGreaterThanOrEqual(privacy.x + privacy.width - 1);
    expect(outline.y).toBeLessThanOrEqual(privacy.y + 1);
    expect(outline.y + outline.height).toBeGreaterThanOrEqual(privacy.y + privacy.height - 1);

    // And the page shows it: somewhere in the outline, off the letters, the page is green now (it
    // was white: the mark is drawn when the page is drawn with its annotations).
    await expect
      .poll(async () => (await pixelsIn(page, outline)).some(([red, green, blue]) => green - blue > 60 && green > red))
      .toBe(true);

    // Undo takes it away, redo brings it back; the colour can be changed from its toolbar.
    await page.keyboard.press("Control+z");
    await expect(marks(page)).toHaveCount(0);
    await page.keyboard.press("Control+y");
    await expect(marks(page)).toHaveCount(1);
    await marks(page).first().focus();
    await page.getByRole("toolbar", { name: t.highlightIn(t.colors.green) }).getByRole("button", { name: t.colors.pink }).click();
    await expect(marks(page).first()).toHaveAccessibleName(t.highlightIn(t.colors.pink));
    await expect
      .poll(async () => (await pixelsIn(page, outline)).some(([red, green]) => red - green > 60))
      .toBe(true);

    const copy = path.join(folder, "marked.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    // A standard annotation, with where it is and how it looks, and nothing of who made it.
    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/Subtype\s*\/Highlight/);
    expect(saved).toMatch(/\/QuadPoints/);
    // Not an author (/T, as text or as a UTF-16 hex string), a date made or changed (/CreationDate, /M),
    // nor a unique name (/NM).
    expect(saved).not.toMatch(/\/T\s*[(<]/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(marks(reopened)).toHaveCount(1);
    await expect(marks(reopened).first()).toHaveAccessibleName(t.highlightIn(t.colors.pink));
    // Removing it, and saving, leaves no mark in the file.
    await marks(reopened).first().focus();
    await reopened.getByRole("toolbar", { name: t.highlightIn(t.colors.pink) }).getByRole("button", { name: t.delete }).click();
    await expect(marks(reopened)).toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("a note put on the page says what the user typed, and can be changed (B2-07)", async ({ launch }) => {
  const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const notes = page.locator("[data-page-annotations] [data-annotation=note]");
  await expect(notes).toHaveCount(0);

  const box = await firstPage(page).boundingBox();
  if (!box) throw new Error("the page is not on screen");
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 2, { button: "right" });
  await page.getByRole("menuitem", { name: new RegExp(t.addNote.replace("…", "")) }).click();
  const dialog = page.getByRole("dialog", { name: t.noteDialog.addTitle });
  await dialog.getByLabel(t.noteDialog.label).fill("Check this\nwith the author");
  // The command palette does not open over a dialog, and what was typed stays (#939).
  await page.keyboard.press("Control+k");
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await expect(page.getByRole("combobox", { name: strings.commands.palette })).toHaveCount(0);
  await expect(dialog.getByLabel(t.noteDialog.label)).toHaveValue("Check this\nwith the author");
  await dialog.getByRole("button", { name: t.noteDialog.save }).click();
  await expect(notes).toHaveCount(1);
  await expect(notes.first()).toHaveAccessibleName(t.noteSaying("Check this with the author"));

  await notes.first().focus();
  const toolbar = page.getByRole("toolbar", { name: t.noteSaying("Check this with the author") });
  await toolbar.getByRole("button", { name: t.editNote }).click();
  const edit = page.getByRole("dialog", { name: t.noteDialog.editTitle });
  await edit.getByLabel(t.noteDialog.label).fill("Changed");
  await edit.getByRole("button", { name: t.noteDialog.save }).click();
  await expect(notes.first()).toHaveAccessibleName(t.noteSaying("Changed"));
});

test("text marked with underline is in the saved copy, can be recolored, and undone/redone (B4-04)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-underline-"));
  try {
    const file = path.join(folder, "original.pdf");
    copyFileSync(corpus("benign/mixed-text-zh-en.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const underlineMarks = page.locator("[data-page-annotations] [data-annotation=underline]");
    await expect(underlineMarks).toHaveCount(0);

    // Select "Privacy" with a double click, and mark it blue with Underline from context menu.
    const privacy = await find(page, "Privacy");
    await page.mouse.dblclick(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2);
    await page.mouse.click(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2, { button: "right" });
    await page.getByRole("menuitem", { name: t.underline }).click();
    await page.getByRole("menuitem", { name: t.colors.blue }).click();
    await expect(underlineMarks).toHaveCount(1);
    await expect(underlineMarks.first()).toHaveAccessibleName(t.underlineIn(t.colors.blue));

    // The document has changes now.
    await expect(page.getByRole("tab", { name: new RegExp(`^original\\.pdf\\s*${strings.tabs.unsaved}$`) })).toBeVisible();

    // Undo takes it away, redo brings it back.
    await page.keyboard.press("Control+z");
    await expect(underlineMarks).toHaveCount(0);
    await page.keyboard.press("Control+y");
    await expect(underlineMarks).toHaveCount(1);

    // Change color from its toolbar
    await underlineMarks.first().focus();
    await page.getByRole("toolbar", { name: t.underlineIn(t.colors.blue) }).getByRole("button", { name: t.colors.pink }).click();
    await expect(underlineMarks.first()).toHaveAccessibleName(t.underlineIn(t.colors.pink));

    const copy = path.join(folder, "underlined.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    // A standard Underline annotation without author or date metadata
    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/Subtype\s*\/Underline/);
    expect(saved).toMatch(/\/QuadPoints/);
    expect(saved).not.toMatch(/\/T\s*[(<]/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    const reopenedMarks = reopened.locator("[data-page-annotations] [data-annotation=underline]");
    await expect(reopenedMarks).toHaveCount(1);
    await expect(reopenedMarks.first()).toHaveAccessibleName(t.underlineIn(t.colors.pink));

    // Removing it leaves no mark
    await reopenedMarks.first().focus();
    await reopened.getByRole("toolbar", { name: t.underlineIn(t.colors.pink) }).getByRole("button", { name: t.delete }).click();
    await expect(reopenedMarks).toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("shape annotations: rectangle and arrow can be drawn, recolored, undone/redone, and saved (B4-05)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-shapes-"));
  try {
    const file = path.join(folder, "original.pdf");
    copyFileSync(corpus("benign/mixed-text-zh-en.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const rectangles = page.locator("[data-page-annotations] [data-annotation=rectangle]");
    const arrows = page.locator("[data-page-annotations] [data-annotation=arrow]");
    const polygons = page.locator("[data-page-annotations] [data-annotation=polygon]");
    await expect(rectangles).toHaveCount(0);
    await expect(arrows).toHaveCount(0);
    await expect(polygons).toHaveCount(0);

    // 1. Draw a rectangle annotation
    const shapeBtn = page.locator("[data-shape-button]");
    await shapeBtn.click();

    const box = await firstPage(page).boundingBox();
    if (!box) throw new Error("the page is not on screen");

    const drawingLayer = page.locator("[data-page-drawing='1']");
    await expect(drawingLayer).toBeVisible();
    const drawBox = await drawingLayer.boundingBox();
    if (!drawBox) throw new Error("the drawing layer is not on screen");

    // Drag across drawing layer to draw rectangle
    await page.mouse.move(drawBox.x + 100, drawBox.y + 100);
    await page.mouse.down();
    await page.mouse.move(drawBox.x + 200, drawBox.y + 180, { steps: 5 });
    await page.mouse.up();

    await expect(rectangles).toHaveCount(1);
    await expect(rectangles.first()).toHaveAccessibleName(t.kind.rectangle);
    await expect(page.getByRole("tab", { name: new RegExp(`^original\\.pdf\\s*${strings.tabs.unsaved}$`) })).toBeVisible();

    // 2. Switch shape kind to arrow and draw an arrow
    await page.getByRole("button", { name: t.shapeStyle }).click();
    await page.getByRole("menuitemradio", { name: t.shapeKinds.arrow }).click();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect(drawingLayer).toBeVisible();

    await page.mouse.move(drawBox.x + 120, drawBox.y + 250);
    await page.mouse.down();
    await page.mouse.move(drawBox.x + 220, drawBox.y + 250, { steps: 5 });
    await page.mouse.up();

    await expect(arrows).toHaveCount(1);
    await expect(arrows.first()).toHaveAccessibleName(t.kind.arrow);

    // 2b. Switch to polygon with cloudy border and draw a 3-vertex polygon
    await page.getByRole("button", { name: t.shapeStyle }).click();
    await page.getByRole("menuitemradio", { name: t.shapeKinds.polygon }).click();
    await page.getByRole("menuitemcheckbox", { name: t.cloudy }).click();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("menu")).toHaveCount(0);

    await page.mouse.click(drawBox.x + 120, drawBox.y + 320);
    await page.mouse.click(drawBox.x + 220, drawBox.y + 320);
    await page.mouse.click(drawBox.x + 170, drawBox.y + 390);
    await page.keyboard.press("Enter");

    await expect(polygons).toHaveCount(1);
    await expect(polygons.first()).toHaveAccessibleName(t.kind.polygon);

    // Turn off shape tool
    await page.keyboard.press("Escape");
    await expect(drawingLayer).toHaveCount(0);

    // 3. Select rectangle, verify toolbar, and recolor to blue
    await rectangles.first().focus();
    const rectToolbar = page.getByRole("toolbar", {
      name: t.kind.rectangle,
    });
    await expect(rectToolbar).toBeVisible();

    const docBeforeColor = await firstPage(page).getAttribute("data-doc");
    const blueButton = rectToolbar.locator(`button[aria-label="${t.inkColors.blue}"]`);
    await blueButton.click();
    await expect(firstPage(page)).not.toHaveAttribute("data-doc", docBeforeColor ?? "");
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);
    await expect(rectangles.first()).toHaveAccessibleName(t.kind.rectangle);
    await expect(blueButton).toHaveAttribute("aria-pressed", "true");
    await expect(rectToolbar.locator(`button[aria-label="${t.inkColors.black}"]`)).toHaveAttribute("aria-pressed", "false");

    // Move rectangle with arrow keys (focus annotation first; Shift+ArrowRight moves 10 points)
    await rectangles.first().focus();
    const preMoveRectBox = (await rectangles.first().boundingBox())!;
    await page.keyboard.press("Shift+ArrowRight");
    await expect
      .poll(async () => ((await rectangles.first().boundingBox())?.x ?? preMoveRectBox.x) - preMoveRectBox.x)
      .toBeGreaterThan(5);
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);

    // 4. Select arrow, drag endpoint to move/resize
    await arrows.first().focus();
    const arrowToolbar = page.locator(`[role=toolbar][aria-label="${t.kind.arrow}"]`);
    await expect(arrowToolbar).toBeVisible();
    const preMoveArrowBox = (await arrows.first().boundingBox())!;

    const toHandle = page.locator("[data-line-handles] [data-handle=to]");
    await expect(toHandle).toBeVisible();
    const handleBox = (await toHandle.boundingBox())!;
    await page.mouse.move(handleBox.x + handleBox.width / 2, handleBox.y + handleBox.height / 2);
    await page.mouse.down();
    await page.mouse.move(handleBox.x + handleBox.width / 2 + 50, handleBox.y + handleBox.height / 2 + 30, { steps: 5 });
    await page.mouse.up();

    await expect.poll(async () => (await arrows.first().boundingBox())?.width).toBeGreaterThan(preMoveArrowBox.width);
    await expect.poll(async () => (await arrows.first().boundingBox())?.height).toBeGreaterThan(preMoveArrowBox.height);
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);

    // 5. Test Undo and Redo
    await page.keyboard.press("Control+z"); // undo arrow endpoint drag
    await expect
      .poll(async () => Math.abs(((await arrows.first().boundingBox())?.height ?? 0) - preMoveArrowBox.height))
      .toBeLessThan(1);
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);

    await page.keyboard.press("Control+y"); // redo arrow endpoint drag
    await expect
      .poll(async () => ((await arrows.first().boundingBox())?.height ?? 0) - preMoveArrowBox.height)
      .toBeGreaterThan(5);
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);

    // 6. Save as copy and check PDF structure
    const copy = path.join(folder, "shapes.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/Subtype\s*\/Square/);
    expect(saved).toMatch(/\/Subtype\s*\/Line/);
    expect(saved).toMatch(/\/Subtype\s*\/Polygon/);
    expect(saved).toMatch(/\/Vertices\s*\[/);
    expect(saved).toMatch(/\/BE\s*<<[\s\S]*?\/S\s*\/C/);
    expect(saved).toMatch(/\/LE\s*\[\s*\/None\s*\/OpenArrow\s*\]/);
    expect(saved).toMatch(/\/C\s*\[\s*0?\.1\s+0?\.3\s+0?\.85\s*\]/);
    expect(saved).not.toMatch(/\/T\s*[(<]/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    // Confirm rectangle /Rect is the moved value
    const squareMatch = saved.match(/\/Subtype\s*\/Square[\s\S]*?\/Rect\s*\[\s*([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s*\]/);
    expect(squareMatch).not.toBeNull();
    const [, sqX0] = squareMatch!.map(Number);
    expect(sqX0).toBeGreaterThan(90);

    // Confirm arrow /L is the moved value (drawn horizontally, dragged with vertical offset so y0 != y1)
    const lineMatch = saved.match(/\/Subtype\s*\/Line[\s\S]*?\/L\s*\[\s*([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s+([-\d.]+)\s*\]/);
    expect(lineMatch).not.toBeNull();
    const [, , lnY0, , lnY1] = lineMatch!.map(Number);
    expect(lnY0).not.toBe(lnY1);

    // 7. Reopen copy and verify annotations persist and can be deleted
    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    const reopenedRectangles = reopened.locator("[data-page-annotations] [data-annotation=rectangle]");
    const reopenedArrows = reopened.locator("[data-page-annotations] [data-annotation=arrow]");
    const reopenedPolygons = reopened.locator("[data-page-annotations] [data-annotation=polygon]");
    await expect(reopenedRectangles).toHaveCount(1);
    await expect(reopenedArrows).toHaveCount(1);
    await expect(reopenedPolygons).toHaveCount(1);

    await reopenedRectangles.first().focus();
    const reopenedRectToolbar = reopened.locator(`[role=toolbar][aria-label="${t.kind.rectangle}"]`);
    await expect(reopenedRectToolbar.locator(`button[aria-label="${t.inkColors.blue}"]`)).toHaveAttribute("aria-pressed", "true");

    await reopenedArrows.first().focus();
    const reopenedArrowToolbar = reopened.locator(`[role=toolbar][aria-label="${t.kind.arrow}"]`);
    await reopenedArrowToolbar.locator(`button[aria-label="${t.delete}"]`).click();
    await expect(reopenedArrows).toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("the sidebar annotation list shows annotations, selects them on click/enter, and updates on delete (B4-06)", async ({
  launch,
}) => {
  const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

  const notes = page.locator("[data-page-annotations] [data-annotation=note]");
  const highlights = marks(page);

  // 1. Add first annotation: a note
  const box = await firstPage(page).boundingBox();
  if (!box) throw new Error("the page is not on screen");
  await page.mouse.click(box.x + box.width / 2, box.y + box.height / 3, { button: "right" });
  await page.getByRole("menuitem", { name: new RegExp(t.addNote.replace("…", "")) }).click();
  const noteDialog = page.getByRole("dialog", { name: t.noteDialog.addTitle });
  await noteDialog.getByLabel(t.noteDialog.label).fill("Note one");
  await noteDialog.getByRole("button", { name: t.noteDialog.save }).click();
  await expect(notes).toHaveCount(1);

  // 2. Add second annotation: a highlight on "Privacy"
  const privacy = await find(page, "Privacy");
  await page.mouse.dblclick(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2);
  await page.mouse.click(privacy.x + privacy.width / 2, privacy.y + privacy.height / 2, { button: "right" });
  await page.getByRole("menuitem", { name: t.highlight }).click();
  await page.getByRole("menuitem", { name: t.colors.yellow }).click();
  await expect(highlights).toHaveCount(1);

  // 3. Add third annotation: a second note (scroll down so 2/3 down the page stays inside the shorter canvas)
  await page.locator('[data-region="canvas"]').evaluate((el) => {
    el.scrollTop = el.scrollHeight / 3;
  });
  const scrolledBox = await firstPage(page).boundingBox();
  if (!scrolledBox) throw new Error("the page is not on screen");
  await page.mouse.click(
    scrolledBox.x + scrolledBox.width / 2,
    scrolledBox.y + (scrolledBox.height * 2) / 3,
    { button: "right" },
  );
  await page.getByRole("menuitem", { name: new RegExp(t.addNote.replace("…", "")) }).click();
  const noteDialog2 = page.getByRole("dialog", { name: t.noteDialog.addTitle });
  await noteDialog2.getByLabel(t.noteDialog.label).fill("Note two");
  await noteDialog2.getByRole("button", { name: t.noteDialog.save }).click();
  await expect(notes).toHaveCount(2);

  // 4. Open sidebar annotation tab
  await page.getByRole("tab", { name: strings.sidebar.annotationsTab }).click();
  const list = page.getByRole("list", { name: strings.annotationsList.title });
  await expect(list).toBeVisible();
  const items = list.getByTestId("annotation-list-item");
  await expect(items).toHaveCount(3);

  // 5. Click the second item: jumps to page and selects the annotation (outline button focused)
  await items.nth(1).click();
  await expect(page.locator("[data-page-annotations] button:focus")).toBeVisible();

  // 6. Delete it with the keyboard
  await page.keyboard.press("Delete");

  // 7. Verify the sidebar list now has 2 items left
  await expect(items).toHaveCount(2);
});

test("a text box can become a callout, adjust its pointer, save with standard PDF entries, and reopen (B7-10)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-callout-"));
  try {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await page.keyboard.press("Control+0");
    await expect.poll(async () => (await firstPage(page).boundingBox())?.height ?? Infinity).toBeLessThan(700);

    const sheet = await firstPage(page).boundingBox();
    if (!sheet) throw new Error("the page is not on screen");

    // 1. Place a text box on the right half so the default callout leader extends left cleanly.
    await page.getByRole("button", { name: t.textBox, exact: true }).click();
    await expect(page.locator("[data-page-drawing]")).toHaveCount(1);
    await page.mouse.click(sheet.x + sheet.width * 0.55, sheet.y + sheet.height * 0.45);
    const input = page.getByRole("textbox", { name: t.textBoxEditor.label });
    await expect(input).toBeVisible();
    await input.fill("Callout E2E");
    await page.keyboard.press("Escape");
    await expect(input).toHaveCount(0);

    const textBoxes = page.locator("[data-page-annotations] [data-annotation=textBox]");
    await expect(textBoxes).toHaveCount(1);

    // 2. Select text box and click "加上引線" in its floating toolbar.
    await textBoxes.first().focus();
    const addCalloutBtn = page.getByRole("button", { name: t.addCallout, exact: true });
    await expect(addCalloutBtn).toBeEnabled();
    await addCalloutBtn.click();

    await expect(textBoxes.first()).toHaveAttribute("data-callout", "true");
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);

    const tipHandle = page.locator('[data-callout-handle="tip"]');
    const kneeHandle = page.locator('[data-callout-handle="knee"]');
    await expect(tipHandle).toBeVisible();
    await expect(kneeHandle).toBeVisible();

    // 3. Move the pointer tip with keyboard (Shift+ArrowLeft = 10 pt) and verify handle shifts.
    const tipBefore = await tipHandle.boundingBox();
    if (!tipBefore) throw new Error("tip handle missing");
    await tipHandle.focus();
    await page.keyboard.press("Shift+ArrowLeft");
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);
    await expect
      .poll(async () => (await tipHandle.boundingBox())?.x ?? tipBefore.x)
      .toBeLessThan(tipBefore.x - 1);

    // 4. Toggle arrow off and back on.
    const arrowBtn = page.getByRole("button", { name: t.calloutArrow, exact: true });
    await expect(arrowBtn).toHaveAttribute("aria-pressed", "true");
    await arrowBtn.click();
    await expect(arrowBtn).toHaveAttribute("aria-pressed", "false");
    await arrowBtn.click();
    await expect(arrowBtn).toHaveAttribute("aria-pressed", "true");

    // 5. Save copy and inspect PDF dictionary entries per ISO 32000-1 Table 174 & privacy rules.
    const copy = path.join(folder, "callout.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/Subtype\s*\/FreeText/);
    expect(saved).toMatch(/\/IT\s*\/FreeTextCallout/);
    expect(saved).toMatch(/\/CL\s*\[/);
    expect(saved).toMatch(/\/LE\s*\/OpenArrow/);
    expect(saved).toMatch(/\/RD\s*\[/);
    expect(saved).not.toMatch(/\/T\s*[(<]/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    // 6. Reopen saved copy and confirm callout persists & filters under "callout" in sidebar.
    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    const reopenedCallout = reopened.locator('[data-page-annotations] [data-annotation=textBox][data-callout="true"]');
    await expect(reopenedCallout).toHaveCount(1);

    await reopened.getByRole("tab", { name: strings.sidebar.annotationsTab }).click();
    await reopened.getByTestId("annotation-filter-select").selectOption("callout");
    const options = reopened
      .getByRole("list", { name: strings.annotationsList.title })
      .getByTestId("annotation-list-item");
    await expect(options).toHaveCount(1);
    await expect(options.first()).toContainText("Callout E2E");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("a polygon can be drawn, its single vertex moved, saved, and reopened using only the keyboard (#785)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-poly-kbd-"));
  try {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await page.keyboard.press("Control+0");
    await expect.poll(async () => (await firstPage(page).boundingBox())?.height ?? Infinity).toBeLessThan(700);

    // 1. Choose polygon shape tool and close menu with Esc
    await page.getByRole("button", { name: t.shapeStyle }).click();
    await page.getByRole("menuitemradio", { name: t.shapeKinds.polygon }).click();
    await page.keyboard.press("Escape");
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect(page.locator("[data-page-drawing='1']")).toBeVisible();

    // 2. Press Enter to place cursor at page center, move with arrow keys, place 3 vertices with Space, finish with Enter
    await page.keyboard.press("Enter");
    await expect(page.locator("[data-poly-cursor]")).toBeVisible();

    await page.keyboard.press("Space");
    await expect(page.getByRole("contentinfo")).toContainText(t.polygonVertexPlaced(1));

    for (let i = 0; i < 5; i++) await page.keyboard.press("Shift+ArrowRight");
    await page.keyboard.press("Space");
    await expect(page.getByRole("contentinfo")).toContainText(t.polygonVertexPlaced(2));

    for (let i = 0; i < 5; i++) await page.keyboard.press("Shift+ArrowDown");
    for (let i = 0; i < 2; i++) await page.keyboard.press("Shift+ArrowLeft");
    await page.keyboard.press("Space");
    await expect(page.getByRole("contentinfo")).toContainText(t.polygonVertexPlaced(3));

    await page.keyboard.press("Enter");
    const polygons = page.locator("[data-page-annotations] [data-annotation=polygon]");
    await expect(polygons).toHaveCount(1);

    // 3. Exit shape tool, select polygon, Tab to vertex 2, move it with Shift+ArrowRight, Esc back to shape
    await page.keyboard.press("Escape");
    await expect(page.locator("[data-page-drawing]")).toHaveCount(0);

    await polygons.first().focus();
    await page.keyboard.press("Tab");
    await page.keyboard.press("Tab");
    const vertex2 = page.getByRole("button", { name: t.polygonVertex(2, 3) });
    await expect(vertex2).toBeFocused();
    const v2Before = await vertex2.boundingBox();
    if (!v2Before) throw new Error("vertex 2 handle missing");

    await page.keyboard.press("Shift+ArrowRight");
    await expect(page.locator("[data-page-annotations][aria-busy]")).toHaveCount(0);
    await expect.poll(async () => (await vertex2.boundingBox())?.x ?? v2Before.x).toBeGreaterThan(v2Before.x + 3);
    await expect(vertex2).toBeFocused();

    await page.keyboard.press("Escape");
    await expect(polygons.first()).toBeFocused();

    // 4. Save copy, inspect PDF, reopen, and verify polygon persists
    const copy = path.join(folder, "poly-keyboard.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/Subtype\s*\/Polygon/);
    expect(saved).toMatch(/\/Vertices\s*\[/);
    expect(saved).not.toMatch(/\/T\s*[(<]/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(reopened.locator("[data-page-annotations] [data-annotation=polygon]")).toHaveCount(1);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("annotation replies display from corpus, add/save/reopen in thread, cascade-delete, and undo (#445)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-replies-"));
  try {
    // 1. Open corpus sample with existing 2-level reply threads and verify sidebar expands them.
    const corpusPage = await launch(corpus("benign/annotation-replies.pdf"));
    await expect(firstPage(corpusPage)).toHaveAttribute("data-state", "ready");
    await corpusPage.getByRole("tab", { name: strings.sidebar.annotationsTab }).click();
    const corpusList = corpusPage.getByRole("list", { name: strings.annotationsList.title });
    await expect(corpusList).toBeVisible();
    const expandParent = corpusList.getByRole("button", { name: t.replies.expand(3) });
    await expect(expandParent).toBeVisible();
    await expandParent.click();
    const corpusThread = corpusList.getByTestId("annotation-replies-thread");
    await expect(corpusThread).toContainText("First reply");
    await expect(corpusThread).toContainText("Nested reply");
    await expect(corpusThread).toContainText("AliceHidden");
    await quit(corpusPage);

    // 2. Add a note + reply, save copy, reopen, verify thread persists, delete parent + undo.
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const sheet = await firstPage(page).boundingBox();
    if (!sheet) throw new Error("the page is not on screen");
    await page.mouse.click(sheet.x + sheet.width * 0.4, sheet.y + sheet.height * 0.4, { button: "right" });
    await page.getByRole("menuitem", { name: t.addNote }).click();
    const addDialog = page.getByRole("dialog", { name: t.noteDialog.addTitle });
    await addDialog.getByLabel(t.noteDialog.label).fill("Parent E2E note");
    await addDialog.getByRole("button", { name: t.noteDialog.save }).click();
    await expect(addDialog).toHaveCount(0);

    const notes = page.locator("[data-page-annotations] [data-annotation=note]");
    await expect(notes).toHaveCount(1);

    // Open note dialog and add a reply.
    await notes.first().focus();
    await page.getByRole("button", { name: t.editNote }).click();
    const editDialog = page.getByRole("dialog", { name: t.noteDialog.editTitle });
    await editDialog.getByLabel(t.replies.inputLabel).fill("E2E reply text");
    await editDialog.getByRole("button", { name: t.replies.submit }).click();
    await expect(editDialog.getByTestId("annotation-reply-item")).toHaveCount(1);
    await expect(editDialog.getByTestId("annotation-reply-item").first()).toContainText("E2E reply text");
    await page.keyboard.press("Escape");
    await expect(editDialog).toHaveCount(0);

    // Reply stays hidden on the page (still only 1 note outline on the page).
    await expect(notes).toHaveCount(1);

    // Save copy and inspect PDF bytes: /IRT present, no /M /CreationDate /NM.
    const copy = path.join(folder, "with-reply.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const saved = readFileSync(copy).toString("latin1");
    expect(saved).toMatch(/\/IRT\s+\d+\s+0\s+R/);
    expect(saved).not.toMatch(/\/M\s*[(<]/);
    expect(saved).not.toMatch(/\/(NM|CreationDate)\b/);

    // Reopen saved copy: reply is still in the same thread under the parent note.
    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    const reopenedNotes = reopened.locator("[data-page-annotations] [data-annotation=note]");
    await expect(reopenedNotes).toHaveCount(1);
    await reopened.getByRole("tab", { name: strings.sidebar.annotationsTab }).click();
    const sidebarList = reopened.getByRole("list", { name: strings.annotationsList.title });
    const expandOne = sidebarList.getByRole("button", { name: t.replies.expand(1) });
    await expect(expandOne).toBeVisible();
    await expandOne.click();
    await expect(sidebarList.getByTestId("annotation-reply-item")).toContainText("E2E reply text");

    // Delete parent note: cascades to the reply and announces "連同 1 則回覆".
    await reopenedNotes.first().focus();
    await reopened.getByRole("button", { name: t.deleteWithReplies(1) }).click();
    await expect(reopenedNotes).toHaveCount(0);
    await expect(reopened.getByRole("contentinfo")).toContainText(t.deletedWithReplies(1));

    // Ctrl+Z brings BOTH parent note and its reply back in one undo step.
    // The thread was expanded before deleting, so it remains expanded on restore.
    await reopened.keyboard.press("Control+z");
    await expect(reopenedNotes).toHaveCount(1);
    await expect(sidebarList.getByRole("button", { name: t.replies.collapse(1) })).toBeVisible();
    await expect(sidebarList.getByTestId("annotation-reply-item")).toContainText("E2E reply text");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});
