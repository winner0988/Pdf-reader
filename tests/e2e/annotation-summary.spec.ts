// The annotation summary (B3-18) in the real app. Two words are marked with the highlighter, the
// one further right first; the summary lists them as the page is read, with the words they cover,
// in the file chosen in the system's save dialog (answered here through UI Automation).
import { copyFileSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";

const t = strings.exportAnnotations;

/** Searches for `query` and returns where its only hit is on screen. */
async function find(page: Page, query: string) {
  await page.keyboard.press("Control+f");
  const input = page.getByRole("textbox", { name: strings.search.placeholder });
  await input.fill(query);
  await input.press("Enter");
  const hit = page.locator("[data-highlights] polygon:not([data-current])");
  await expect(hit).toHaveCount(1);
  const box = await hit.boundingBox();
  if (!box) throw new Error(`${query} is not on screen`);
  await page.keyboard.press("Escape");
  return box;
}

/** Selects the word `query` with a double click and marks it with the highlighter. */
async function highlight(page: Page, query: string) {
  const word = await find(page, query);
  const middle = { x: word.x + word.width / 2, y: word.y + word.height / 2 };
  await page.mouse.dblclick(middle.x, middle.y);
  await page.mouse.click(middle.x, middle.y, { button: "right" });
  await page.getByRole("menuitem", { name: strings.annotations.highlight }).click();
  await page.getByRole("menuitem", { name: strings.annotations.colors.yellow }).click();
}

const marks = (page: Page) => page.locator("[data-page-annotations] [data-annotation=highlight]");

test.describe("annotation summary", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-summary-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("lists the marks as the page is read, with the words they cover (B3-18)", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await highlight(page, "Reader");
    await expect(marks(page)).toHaveCount(1);
    await highlight(page, "Privacy");
    await expect(marks(page)).toHaveCount(2);

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(`^${strings.menu.exportAnnotations}`) }).click();
    const dialog = page.getByRole("dialog", { name: t.title });
    await dialog.getByRole("radio", { name: t.markdown }).check();
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "summary.md");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(2));
    expect(existsSync(file), `${dialogReport}\nthe folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    const lines = readFileSync(file, "utf8").split("\r\n");
    expect(lines.slice(0, 4)).toEqual(["# mixed-text-zh-en.pdf", "", "## 第 1 頁", ""]);
    // Read from the left, though "Reader" was marked first.
    expect(lines[4]).toMatch(/^- \*\*螢光筆標示\*\*：Privacy/);
    expect(lines[5]).toBe("- **螢光筆標示**：Reader");
    expect(lines.slice(6)).toEqual([""]);
    // Written whole: no temporary file is left behind.
    expect(readdirSync(folder)).toEqual(["summary.md"]);
  });

  test("says so when the document has no annotations, and writes nothing", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(`^${strings.menu.exportAnnotations}`) }).click();
    const dialog = page.getByRole("dialog", { name: t.title });
    await dialog.getByRole("button", { name: t.start }).click();
    await expect(dialog.getByRole("status")).toHaveText(t.empty);
    expect(readdirSync(folder)).toEqual([]);
  });
});

test.describe("XFDF export", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-xfdf-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("exports annotations as standard XFDF without private data (B5-09)", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await highlight(page, "Reader");
    await expect(marks(page)).toHaveCount(1);
    await highlight(page, "Privacy");
    await expect(marks(page)).toHaveCount(2);

    const file = path.join(folder, "export.xfdf");
    const dialogReport = answerFileDialog(page, { path: file });

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: strings.menu.exportXfdf }).click();

    await dialogReport;
    await expect(page.getByRole("contentinfo")).toContainText(strings.exportXfdf.done(2));
    expect(existsSync(file)).toBe(true);

    const xml = readFileSync(file, "utf8");
    const parseResult = await page.evaluate((content) => {
      const parser = new DOMParser();
      const doc = parser.parseFromString(content, "application/xml");
      const errorNode = doc.querySelector("parsererror");
      if (errorNode) return { error: errorNode.textContent };
      const root = doc.documentElement;
      const annots = root.querySelector("annots");
      const f = root.querySelector("f");
      const highlights = annots ? Array.from(annots.querySelectorAll("highlight")) : [];
      return {
        rootTag: root.tagName,
        xmlns: root.getAttribute("xmlns"),
        annotsCount: highlights.length,
        href: f?.getAttribute("href"),
      };
    }, xml);

    expect(parseResult.error).toBeUndefined();
    expect(parseResult.rootTag).toBe("xfdf");
    expect(parseResult.xmlns).toBe("http://ns.adobe.com/xfdf/");
    expect(parseResult.annotsCount).toBe(2);
    expect(parseResult.href).toBe("mixed-text-zh-en.pdf");

    // Privacy checks: no paths, no title, no date, no creationdate, no subject, no IDs
    expect(xml).not.toContain("title=");
    expect(xml).not.toContain("date=");
    expect(xml).not.toContain("creationdate=");
    expect(xml).not.toContain("subject=");
    expect(xml).not.toContain("<ids");
    expect(xml).not.toContain(folder);

    expect(readdirSync(folder)).toEqual(["export.xfdf"]);
  });

  test("says so when the document has no annotations when exporting XFDF", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: strings.menu.exportXfdf }).click();
    await expect(page.getByRole("contentinfo")).toContainText(strings.exportXfdf.empty);
    expect(readdirSync(folder)).toEqual([]);
  });
});

test.describe("XFDF import", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-xfdf-import-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("imports exported XFDF annotations into another copy and undoes in one step (B5-10)", async ({ launch }) => {
    const source = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(source.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await highlight(source, "Reader");
    await expect(marks(source)).toHaveCount(1);
    await highlight(source, "Privacy");
    await expect(marks(source)).toHaveCount(2);

    const xfdfFile = path.join(folder, "exported.xfdf");
    const saveReport = answerFileDialog(source, { path: xfdfFile });
    await source.getByRole("button", { name: strings.toolbar.more }).click();
    await source.getByRole("menuitem", { name: strings.menu.exportXfdf }).click();
    await saveReport;
    await expect(source.getByRole("contentinfo")).toContainText(strings.exportXfdf.done(2));
    expect(existsSync(xfdfFile)).toBe(true);
    await quit(source);

    const targetPdf = path.join(folder, "mixed-text-zh-en.pdf");
    copyFileSync(corpus("benign/mixed-text-zh-en.pdf"), targetPdf);
    const target = await launch(targetPdf);
    await expect(target.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await expect(marks(target)).toHaveCount(0);

    const openReport = answerFileDialog(target, { path: xfdfFile });
    await target.getByRole("button", { name: strings.toolbar.more }).click();
    await target.getByRole("menuitem", { name: strings.menu.importXfdf }).click();
    await openReport;

    const dialog = target.getByRole("dialog", { name: strings.importXfdf.title });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText(strings.importXfdf.readyCount(2));
    await dialog.getByRole("button", { name: strings.importXfdf.confirm }).click();

    await expect(target.getByRole("contentinfo")).toContainText(strings.importXfdf.done(2));
    await expect(marks(target)).toHaveCount(2);

    // One undo removes the whole import.
    await target.keyboard.press("Control+z");
    await expect(marks(target)).toHaveCount(0);
  });

  test("refuses a malicious XFDF with DOCTYPE and keeps the app usable", async ({ launch }) => {
    const maliciousFile = path.join(folder, "malicious.xfdf");
    writeFileSync(
      maliciousFile,
      '<?xml version="1.0" encoding="UTF-8"?><!DOCTYPE xfdf [<!ENTITY xxe "boom">]><xfdf xmlns="http://ns.adobe.com/xfdf/"><annots/></xfdf>',
      "utf8",
    );

    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");

    const openReport = answerFileDialog(page, { path: maliciousFile });
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: strings.menu.importXfdf }).click();
    await openReport;

    const dialog = page.getByRole("dialog", { name: strings.importXfdf.refusedTitle });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole("alert")).toContainText(strings.importXfdf.refusal.docTypeForbidden);
    await dialog.getByRole("button", { name: strings.importXfdf.close }).first().click();
    await expect(dialog).toBeHidden();
    await expect(marks(page)).toHaveCount(0);

    // Worker and app remain usable after refusing the malicious XFDF.
    await highlight(page, "Reader");
    await expect(marks(page)).toHaveCount(1);
  });
});
