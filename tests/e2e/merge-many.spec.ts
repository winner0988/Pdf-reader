// Merging multiple PDFs into a new file with one bookmark per source (B5-03, #440, ADR 0032) in
// the real app: picking three files through the system open dialog, reordering them, editing a
// bookmark title, saving to a new PDF through the system save dialog, checking the new tab's
// outline hierarchy and page jumps before and after reopening, and confirming the originals did
// not change byte-for-byte.
import { createHash } from "node:crypto";
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Locator, Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, documentTabs, expect, quit, test } from "./app";

const t = strings.mergeMany;

const pageSlot = (page: Page, number: number) =>
  page.getByRole("img", { name: strings.canvas.page(number) }).first();

const hasPages = (page: Page, total: number) =>
  expect(page.getByText(strings.toolbar.pageCount(total), { exact: true })).toBeVisible();

const showsPage = (page: Page, number: number, total: number) =>
  expect(page.getByRole("contentinfo")).toContainText(strings.statusBar.pageStatus(number, total, ""));

const sha256 = (file: string) => createHash("sha256").update(readFileSync(file)).digest("hex");

async function openOutline(page: Page): Promise<Locator> {
  await page.getByRole("tab", { name: strings.sidebar.outlineTab }).click();
  return page.getByRole("tree", { name: strings.sidebar.outlineTab });
}

async function verifyMergedOutlineAndJumps(page: Page) {
  await expect(pageSlot(page, 1)).toHaveAttribute("data-state", "ready");
  await hasPages(page, 11);

  const tree = await openOutline(page);
  // Top-level bookmarks (level 1): reordered [first (4p), src-a-single (1p), src-b-outline (6p)].
  const firstItem = tree.getByRole("treeitem", { name: "第一份文件" });
  const singleItem = tree.getByRole("treeitem", { name: "src-a-single" });
  const outlineItem = tree.getByRole("treeitem", { name: "src-b-outline" });
  await expect(firstItem).toHaveAttribute("aria-level", "1");
  await expect(singleItem).toHaveAttribute("aria-level", "1");
  await expect(outlineItem).toHaveAttribute("aria-level", "1");

  // Level-2 children of src-b-outline are visible because depth-0 nodes start expanded in OutlineTree.
  const chapter1 = tree.getByRole("treeitem", { name: "Chapter 1" });
  const chapter2 = tree.getByRole("treeitem", { name: "Chapter 2" });
  const appendix = tree.getByRole("treeitem", { name: "Appendix" });
  await expect(chapter1).toHaveAttribute("aria-level", "2");
  await expect(chapter2).toHaveAttribute("aria-level", "2");
  await expect(appendix).toHaveAttribute("aria-level", "2");

  // Clicking bookmarks jumps to the shifted target pages (4 + 1 = 5-page offset for src-b-outline).
  await appendix.click();
  await showsPage(page, 11, 11);

  await chapter2.click();
  await showsPage(page, 9, 11);

  await singleItem.click();
  await showsPage(page, 5, 11);

  await firstItem.click();
  await showsPage(page, 1, 11);
}

test.describe("merging multiple PDFs (B5-03, #440)", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-merge-many-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  test("merges three reordered PDFs with bookmarks, jumps to shifted pages, persists on reopen, and leaves originals untouched", async ({
    launch,
  }) => {
    const srcA = path.join(folder, "src-a-single.pdf");
    const srcB = path.join(folder, "src-b-outline.pdf");
    const srcC = path.join(folder, "src-c-mixed.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), srcA);
    copyFileSync(corpus("benign/outline-3-levels.pdf"), srcB);
    copyFileSync(corpus("benign/mixed-page-sizes.pdf"), srcC);
    const hashesBefore = [srcA, srcB, srcC].map(sha256);

    const page = await launch();
    await page.getByRole("button", { name: strings.empty.mergeButton }).click();
    const dialog = page.getByRole("dialog", { name: t.title });
    const addButton = dialog.getByRole("button", { name: t.addFiles });
    await expect(addButton).toBeEnabled();

    // Add all three PDFs in a deterministic order.
    for (const file of [srcA, srcB, srcC]) {
      await addButton.click();
      await answerFileDialog(page, { path: file });
    }

    const list = dialog.getByRole("list", { name: t.listLabel });
    await expect(list.getByRole("listitem")).toHaveCount(3);
    await expect(dialog).toContainText(t.totalSummary(3, 11));

    // Reorder: move src-c-mixed.pdf from position 3 up twice -> [src-c-mixed, src-a-single, src-b-outline].
    await list.getByRole("listitem").nth(2).click();
    const moveUp = dialog.getByRole("button", { name: t.moveUp });
    await moveUp.click();
    await moveUp.click();
    await expect(list.getByRole("listitem").nth(0)).toContainText("src-c-mixed.pdf");
    await expect(list.getByRole("listitem").nth(1)).toContainText("src-a-single.pdf");
    await expect(list.getByRole("listitem").nth(2)).toContainText("src-b-outline.pdf");

    // Edit the first source's bookmark title.
    const firstTitle = list.getByRole("textbox", { name: t.bookmarkTitleLabel("src-c-mixed.pdf") });
    await firstTitle.fill("第一份文件");

    // Merge and save to a new file.
    const output = path.join(folder, "combined.pdf");
    await dialog.getByRole("button", { name: t.merge }).click();
    await answerFileDialog(page, { path: output });

    await expect(page.getByRole("dialog")).toHaveCount(0);
    await expect(page.getByRole("tab", { name: /combined\.pdf/ })).toHaveAttribute("aria-selected", "true");
    await verifyMergedOutlineAndJumps(page);
    await quit(page);

    // Reopen the merged file from disk and verify outline & page jumps are identical.
    const reopened = await launch(output);
    await verifyMergedOutlineAndJumps(reopened);
    await quit(reopened);

    // All three original files are byte-for-byte unchanged.
    expect([srcA, srcB, srcC].map(sha256)).toEqual(hashesBefore);
  });

  test("supports multi-select in the open dialog and leaves no file when the save dialog is cancelled", async ({
    launch,
  }) => {
    const src1 = path.join(folder, "part-1.pdf");
    const src2 = path.join(folder, "part-2.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), src1);
    copyFileSync(corpus("benign/mixed-page-sizes.pdf"), src2);

    const page = await launch();
    await page.getByRole("button", { name: strings.empty.mergeButton }).click();
    const dialog = page.getByRole("dialog", { name: t.title });
    const addButton = dialog.getByRole("button", { name: t.addFiles });
    await expect(addButton).toBeEnabled();

    await addButton.click();
    await answerFileDialog(page, { path: `"${src1}" "${src2}"` });

    const list = dialog.getByRole("list", { name: t.listLabel });
    await expect(list.getByRole("listitem")).toHaveCount(2);
    await expect(dialog).toContainText(t.totalSummary(2, 5));

    // Cancel save dialog -> dialog stays open, no output file, no tab opened.
    await dialog.getByRole("button", { name: t.merge }).click();
    await answerFileDialog(page, "cancel");
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("button", { name: t.merge })).toBeEnabled();
    expect(readdirSync(folder).sort()).toEqual(["part-1.pdf", "part-2.pdf"]);
    await expect(documentTabs(page)).toHaveCount(0);
  });
});
