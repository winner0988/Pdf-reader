// Saving (B2-02) in the real app. There is no editing UI yet (page management, B2-05, adds it),
// so the edit is made through the app's own IPC, as the page would: page 1 is turned a quarter,
// in the document whose pages are shown (`data-doc`).
// The system's save dialog is answered through UI Automation; the window is closed as its close
// button does.
import { createHash } from "node:crypto";
import { copyFileSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, appRunning, closeAppWindow, corpus, expect, quit, test } from "./app";

type TauriWindow = {
  __TAURI_INTERNALS__: { invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown> };
};

const firstPage = (page: Page) => page.getByRole("img", { name: strings.canvas.page(1) }).first();

/** Whether page 1 is drawn wider than tall: turned a quarter. */
const landscape = (page: Page) =>
  firstPage(page)
    .locator("canvas:not([data-detail])")
    .evaluate((canvas: HTMLCanvasElement) => canvas.width > canvas.height);

/** The tab of the edited document, marked as having unsaved changes. */
const unsavedTab = (page: Page) =>
  page.getByRole("tab", { name: new RegExp(`^original\\.pdf\\s*${strings.tabs.unsaved}$`) });

const hash = (file: string) => createHash("sha256").update(readFileSync(file)).digest("hex");

/** Opens a copy of a corpus file from a folder of its own. */
async function openCopy(launch: (file?: string) => Promise<Page>, folder: string) {
  const file = path.join(folder, "original.pdf");
  copyFileSync(corpus("benign/multi-page-10.pdf"), file);
  const page = await launch(file);
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  expect(await landscape(page)).toBe(false);
  return { page, file };
}

/** Turns page 1 through the app's IPC, in the document whose pages are shown. */
async function rotateFirstPage(page: Page) {
  const doc = Number(await firstPage(page).getAttribute("data-doc"));
  await page.evaluate(async (doc) => {
    await (window as unknown as TauriWindow).__TAURI_INTERNALS__.invoke("apply_edit", {
      args: { doc, edit: { kind: "rotatePages", pages: [0], by: "cw90" } },
    });
  }, doc);
  await expect(unsavedTab(page)).toBeVisible();
  await expect.poll(() => landscape(page)).toBe(true);
}

test.describe("saving", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-saving-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  test("an edit saved as another file is in that file, and the original is as it was", async ({ launch }) => {
    const { page, file } = await openCopy(launch, folder);
    const before = hash(file);
    await rotateFirstPage(page);

    await page.keyboard.press("Control+Shift+S");
    const copy = path.join(folder, "rotated.pdf");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    // The tab now stands for the copy, with nothing left to save.
    await expect(page.getByRole("tab", { name: "rotated.pdf" })).toBeVisible();
    expect(hash(file)).toBe(before);

    await quit(page);
    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    expect(await landscape(reopened)).toBe(true);
  });

  test("Ctrl+S writes the edit into the file itself", async ({ launch }) => {
    const { page, file } = await openCopy(launch, folder);
    await rotateFirstPage(page);

    await page.keyboard.press("Control+S");
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await expect(page.getByRole("tab", { name: "original.pdf" })).toBeVisible();

    await quit(page);
    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    expect(await landscape(reopened)).toBe(true);
  });

  test("closing a tab with unsaved changes asks first", async ({ launch }) => {
    const { page, file } = await openCopy(launch, folder);
    const before = hash(file);
    await rotateFirstPage(page);

    await page.keyboard.press("Control+W");
    const question = page.getByRole("dialog", { name: strings.saving.askTitle });
    await question.getByRole("button", { name: strings.saving.cancel }).click();
    await expect(unsavedTab(page)).toBeVisible();

    await page.keyboard.press("Control+W");
    await question.getByRole("button", { name: strings.saving.discard }).click();
    await expect(page.getByRole("heading", { level: 1, name: strings.empty.title })).toBeVisible();
    expect(hash(file)).toBe(before);
  });

  test("the window asks before it closes with unsaved changes, and can save them", async ({ launch }) => {
    const { page, file } = await openCopy(launch, folder);
    await rotateFirstPage(page);

    await closeAppWindow(page);
    const question = page.getByRole("dialog", { name: strings.saving.askTitle });
    await expect(question).toContainText(strings.saving.askOne("original.pdf"));
    await question.getByRole("button", { name: strings.saving.cancel }).click();
    await expect(question).toHaveCount(0);
    expect(appRunning(page)).toBe(true);

    await closeAppWindow(page);
    await question.getByRole("button", { name: strings.saving.save, exact: true }).click();
    await expect.poll(() => appRunning(page), { timeout: 15_000 }).toBe(false);

    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    expect(await landscape(reopened)).toBe(true);
  });

  // Saving adds to a signed file, and the app goes on from there: each save has to keep what the
  // one before wrote (#1017).
  test("a signed document saved again and again keeps every change", async ({ launch }) => {
    const file = path.join(folder, "signed.pdf");
    copyFileSync(corpus("benign/signed.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const edit = async (edit: Record<string, unknown>) => {
      const doc = Number(await firstPage(page).getAttribute("data-doc"));
      await page.evaluate(
        (args) => (window as unknown as TauriWindow).__TAURI_INTERNALS__.invoke("apply_edit", { args }),
        { doc, edit },
      );
      await expect(firstPage(page)).not.toHaveAttribute("data-doc", String(doc));
    };
    const stamp = (x: number) => ({
      kind: "addStamp",
      page: 0,
      rect: { x0: x, y0: 300, x1: x + 150, y1: 350 },
      stamp: "approved",
    });
    const pages = (count: number) =>
      expect(page.getByText(strings.toolbar.pageCount(count), { exact: true })).toBeVisible();

    let before = readFileSync(file);
    const changes = [stamp(50), { kind: "insertBlankPage", at: 1, like: 0 }, stamp(250), stamp(400)];
    for (const [index, change] of changes.entries()) {
      await edit(change);
      await page.keyboard.press("Control+S");
      await expect(page.getByRole("tab", { name: "signed.pdf", exact: true })).toBeVisible();
      await expect(page.getByRole("contentinfo")).toContainText(strings.saving.savedIncremental);
      const now = readFileSync(file);
      expect(now.length, `save ${index + 1} adds to the file`).toBeGreaterThan(before.length);
      expect(now.subarray(0, before.length).equals(before), `save ${index + 1} keeps the file`).toBe(true);
      before = now;
      await pages(index === 0 ? 1 : 2);
    }

    // What is done after that can be undone, one by one.
    await edit(stamp(100));
    await edit({ kind: "rotatePages", pages: [0], by: "cw90" });
    await expect.poll(() => landscape(page)).toBe(true);
    await page.keyboard.press("Control+Z");
    await expect.poll(() => landscape(page)).toBe(false);
    await page.keyboard.press("Control+Z");
    await expect(page.getByRole("tab", { name: "signed.pdf", exact: true })).toBeVisible();

    await quit(page);
    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(reopened.getByText(strings.toolbar.pageCount(2), { exact: true })).toBeVisible();
    const stamps = await reopened.evaluate(async (doc) => {
      const { invoke } = (window as unknown as TauriWindow).__TAURI_INTERNALS__;
      return (await invoke("get_page_annotations", { doc, pageIndex: 0 })) as { kind: string }[];
    }, Number(await firstPage(reopened).getAttribute("data-doc")));
    expect(stamps.filter(({ kind }) => kind === "stamp")).toHaveLength(3);
    await expect(reopened.getByRole("region", { name: strings.signatures.label })).toHaveAttribute(
      "data-signatures",
      "changed",
    );
  });
});
