// Page labels: shows the document's own and accepts them in the page input (B5-07), and changes them
// from the thumbnails (#1007).
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";

test("displays page labels and jumps when typing a label", async ({ launch }) => {
  const page = await launch(corpus("benign/page-labels-styles.pdf"));
  await page.setViewportSize({ width: 1024, height: 700 });
  await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");

  const pageInput = page.getByRole("textbox", { name: strings.toolbar.pageNumberWithLabel("i", 1, 10) });
  await expect(pageInput).toHaveValue("i");

  // Jump by prefixed label 'A-1' (page 9)
  await pageInput.fill("A-1");
  await pageInput.press("Enter");

  const pageInput9 = page.getByRole("textbox", { name: strings.toolbar.pageNumberWithLabel("A-1", 9, 10) });
  await expect(pageInput9).toHaveValue("A-1");
  await expect(page.getByRole("contentinfo")).toContainText(strings.statusBar.pageStatus(9, 10, strings.toolbar.fitWidth));

  // Jump by label 'iv' (page 4)
  await pageInput9.fill("iv");
  await pageInput9.press("Enter");

  const pageInput4 = page.getByRole("textbox", { name: strings.toolbar.pageNumberWithLabel("iv", 4, 10) });
  await expect(pageInput4).toHaveValue("iv");
  await expect(page.getByRole("contentinfo")).toContainText(strings.statusBar.pageStatus(4, 10, strings.toolbar.fitWidth));

  // Check thumbnails on page 4
  await page.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
  const thumbnails = page.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
  const thumb4 = thumbnails.getByRole("option", { name: strings.canvas.pageWithLabel("iv", 4, 10) });
  await expect(thumb4).toBeVisible();
  await expect(thumb4).toHaveAttribute("aria-current", "page");
  await expect(thumb4).toContainText(strings.pages.thumbnailLabel("iv", 4, 10));

  // Delete page 4 (label 'iv') from thumbnails; page labels update to match 9 pages
  await thumb4.click({ button: "right" });
  await page.getByRole("menuitem", { name: new RegExp(`^${strings.pages.delete}`) }).click();
  await expect(page.getByRole("menu")).toHaveCount(0);

  // Toolbar page input now has label '1' and shows count (4 / 9)
  const pageInput4After = page.getByRole("textbox", { name: strings.toolbar.pageNumberWithLabel("1", 4, 9) });
  await expect(pageInput4After).toBeVisible();
  await expect(pageInput4After).toHaveValue("1");
  await expect(page.getByText(strings.toolbar.pageCountWithLabel(4, 9), { exact: true })).toBeVisible();

  // Page 4 thumbnail now has label '1' out of 9 pages
  const newThumb4 = thumbnails.getByRole("option", { name: strings.canvas.pageWithLabel("1", 4, 9) });
  await expect(newThumb4).toBeVisible();
  await expect(newThumb4).toContainText(strings.pages.thumbnailLabel("1", 4, 9));
});

const t = strings.pages.labels;
const list = (page: Page) => page.getByRole("listbox", { name: strings.sidebar.thumbnailsTab });
/** The thumbnail of page `number` of `count` once its label is `label`. */
const labelled = (page: Page, label: string, number: number, count = 10) =>
  list(page).getByRole("option", { name: strings.canvas.pageWithLabel(label, number, count), exact: true });
/** The thumbnail of page `number` while it has no label of its own. */
const plain = (page: Page, number: number) =>
  list(page).getByRole("option", { name: strings.canvas.page(number), exact: true });

test("numbers the front matter and the rest, undoes, and keeps the labels in the saved file (#1007)", async ({
  launch,
}) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-labels-"));
  try {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );
    await page.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();

    const openDialog = async (on: ReturnType<typeof plain>) => {
      await on.click({ button: "right" });
      await page.getByRole("menuitem", { name: strings.pages.pageLabels }).click();
      return page.getByRole("dialog", { name: t.title });
    };
    // Pages 1 to 3: i to iii. The others keep their numbers.
    let dialog = await openDialog(plain(page, 1));
    await expect(dialog.getByRole("button", { name: t.remove })).toBeDisabled();
    await dialog.getByLabel(t.last).fill("3");
    await dialog.getByLabel(t.style).selectOption("lowerRoman");
    await expect(dialog.getByRole("status")).toHaveText(t.preview(1, "i", 3, "iii"));
    await dialog.getByRole("button", { name: t.confirm }).click();
    await expect(labelled(page, "iii", 3)).toBeVisible();
    await expect(plain(page, 4)).toBeVisible();
    await expect(
      page.getByRole("textbox", { name: strings.toolbar.pageNumberWithLabel("i", 1, 10) }),
    ).toHaveValue("i");

    // Page 4 to the end: 1 and on.
    dialog = await openDialog(plain(page, 4));
    await dialog.getByLabel(t.last).fill("10");
    await dialog.getByRole("button", { name: t.confirm }).click();
    await expect(labelled(page, "1", 4)).toBeVisible();
    await expect(labelled(page, "ii", 2)).toBeVisible();

    // One step each way.
    await page.keyboard.press("Control+z");
    await expect(plain(page, 4)).toBeVisible();
    await expect(labelled(page, "iii", 3)).toBeVisible();
    await page.keyboard.press("Control+y");
    await expect(labelled(page, "1", 4)).toBeVisible();

    const copy = path.join(folder, "labelled.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const reopened = await launch(copy);
    await reopened.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
    await expect(labelled(reopened, "iii", 3)).toBeVisible();
    await expect(labelled(reopened, "1", 4)).toBeVisible();

    // And out again.
    await labelled(reopened, "iii", 3).click({ button: "right" });
    await reopened.getByRole("menuitem", { name: strings.pages.pageLabels }).click();
    await reopened.getByRole("dialog", { name: t.title }).getByRole("button", { name: t.remove }).click();
    await expect(plain(reopened, 3)).toBeVisible();
    await expect(plain(reopened, 4)).toBeVisible();
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});

test("deleting a labelled cover leaves the other pages their own labels (#1007)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-labels-"));
  try {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );
    await page.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
    const label = async (number: number, last: number, style: string, prefix: string) => {
      await plain(page, number).click({ button: "right" });
      await page.getByRole("menuitem", { name: strings.pages.pageLabels }).click();
      const dialog = page.getByRole("dialog", { name: t.title });
      await dialog.getByLabel(t.last).fill(String(last));
      await dialog.getByLabel(t.style).selectOption(style);
      await dialog.getByLabel(t.prefix).fill(prefix);
      await dialog.getByRole("button", { name: t.confirm }).click();
      await expect(dialog).toHaveCount(0);
    };
    await label(1, 1, "none", "Cover");
    await expect(labelled(page, "Cover", 1)).toBeVisible();
    await label(2, 10, "decimal", "A-");
    await expect(labelled(page, "A-1", 2)).toBeVisible();

    await labelled(page, "Cover", 1).click({ button: "right" });
    await page.getByRole("menuitem", { name: new RegExp(`^${strings.pages.delete}`) }).click();
    // The menu keeps the keys pressed while it closes (#163).
    await expect(page.getByRole("menu")).toHaveCount(0);
    await expect(labelled(page, "A-1", 1, 9)).toBeVisible();
    await expect(labelled(page, "A-2", 2, 9)).toBeVisible();

    const copy = path.join(folder, "no-cover.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    // The label of the page that is gone is not in the file either.
    const bytes = readFileSync(copy).toString("latin1");
    expect(bytes).toContain("(A-)");
    expect(bytes).not.toContain("Cover");
    const reopened = await launch(copy);
    await reopened.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
    await expect(labelled(reopened, "A-1", 1, 9)).toBeVisible();
    await expect(labelled(reopened, "A-2", 2, 9)).toBeVisible();
  } finally {
    rmSync(folder, { recursive: true, force: true });
  }
});
