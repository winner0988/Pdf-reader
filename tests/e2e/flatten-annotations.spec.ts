// Flattening the annotations (B12-01) in the real app: they are drawn as before, but are part of
// the page. Undone, they are annotations again; saved as another file, they stay page content.
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";

const t = strings.annotations;

const firstPage = (page: Page) => page.getByRole("img", { name: strings.canvas.page(1) });
const annotations = (page: Page) => page.locator("[data-page-annotations] [data-annotation]");

/** How many pixels of the first page, as drawn, are as yellow as the sample's highlighter. */
const yellow = (page: Page) =>
  firstPage(page)
    .locator("canvas:not([data-detail])")
    .evaluate((canvas: HTMLCanvasElement) => {
      const { data } = canvas.getContext("2d")!.getImageData(0, 0, canvas.width, canvas.height);
      let count = 0;
      for (let at = 0; at < data.length; at += 4) {
        if (data[at] > 200 && data[at + 1] > 180 && data[at + 2] < 90) count += 1;
      }
      return count;
    });

async function flatten(page: Page, answer: { path: string } | "cancel") {
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) }).click();
  const dialog = page.getByRole("dialog", { name: t.flattenDialog.title });
  await dialog.getByRole("button", { name: t.flattenDialog.confirm }).click();
  await answerFileDialog(page, answer);
}

test("flattened annotations look the same, can be undone, and are page content in the saved file", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-flatten-annotations-"));
  try {
    const file = path.join(folder, "replies.pdf");
    copyFileSync(corpus("benign/annotation-replies.pdf"), file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await expect(annotations(page)).not.toHaveCount(0);
    const listed = await annotations(page).count();
    await expect.poll(() => yellow(page)).toBeGreaterThan(100);
    const drawn = await yellow(page);

    await flatten(page, "cancel");
    await expect(annotations(page)).toHaveCount(0);
    await expect.poll(async () => Math.abs((await yellow(page)) - drawn) / drawn).toBeLessThan(0.05);
    await page.keyboard.press("Control+z");
    await expect(annotations(page)).toHaveCount(listed);

    const flattened = path.join(folder, "flattened.pdf");
    await flatten(page, { path: flattened });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    // The file it was opened from is as it was.
    expect(readFileSync(file).equals(original)).toBe(true);
    // Nothing of what the notes and their replies said is left in the new one.
    const bytes = readFileSync(flattened).toString("latin1");
    expect(bytes).not.toContain("/Subtype/Highlight");
    expect(bytes).not.toContain("Reply on highlight");
    const reopened = await launch(flattened);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect.poll(async () => Math.abs((await yellow(reopened)) - drawn) / drawn).toBeLessThan(0.05);
    await expect(annotations(reopened)).toHaveCount(0);

    // With nothing left to flatten it says so, and the document stays unchanged.
    await reopened.getByRole("button", { name: strings.toolbar.more }).click();
    await reopened.getByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) }).click();
    await reopened.getByRole("button", { name: t.flattenDialog.confirm }).click();
    await expect(reopened.getByRole("contentinfo")).toContainText(t.flattenNothing);
    await expect(reopened.getByRole("tab", { name: new RegExp(strings.tabs.unsaved) })).toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});
