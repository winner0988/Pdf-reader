// Saving some pages of a document as a PDF of their own, and splitting it into files of so many
// pages (B2-06), by its bookmarks or by size (B11-01), in the real app. The page only says what; the main process shows the system's
// save or folder dialog (answered here through UI Automation) and the worker writes the files.
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";

const t = strings.export;

async function openExport(page: Page) {
  await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: new RegExp(`^${strings.menu.export}`) }).click();
  return page.getByRole("dialog", { name: t.title });
}

/** What the reader says of the page it shows: "第 1 / 3 頁". */
const pageStatus = (page: Page) => page.getByRole("contentinfo");

/**
 * A PDF of `pages` pages with a picture of 30 KB on each, and one of 20 KB that they share: noise,
 * which no compression makes smaller. The noise is the same every time.
 */
function picturesPdf(pages: number): Buffer {
  let state = 1;
  const picture = (side: number) => {
    let noise = "";
    for (let at = 0; at < side * side; at++) {
      state = (Math.imul(state, 1_103_515_245) + 12_345) >>> 0;
      noise += String.fromCharCode((state >>> 16) & 0xff);
    }
    return `<< /Type /XObject /Subtype /Image /Width ${side} /Height ${side} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length ${noise.length} >>\nstream\n${noise}\nendstream`;
  };
  const draw = "q 300 0 0 300 50 400 cm /Own Do Q q 300 0 0 300 50 50 cm /Shared Do Q";
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    `<< /Type /Pages /Count ${pages} /Kids [${Array.from({ length: pages }, (_, page) => `${5 + 2 * page} 0 R`).join(" ")}] >>`,
    picture(141),
    `<< /Length ${draw.length} >>\nstream\n${draw}\nendstream`,
  ];
  for (let page = 0; page < pages; page++) {
    objects.push(
      `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /XObject << /Shared 3 0 R /Own ${6 + 2 * page} 0 R >> >> >>`,
      picture(173),
    );
  }
  let pdf = "%PDF-1.7\n";
  const offsets = objects.map((body, index) => {
    const offset = pdf.length;
    pdf += `${index + 1} 0 obj\n${body}\nendobj\n`;
    return offset;
  });
  const xref = pdf.length;
  pdf += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets) pdf += `${String(offset).padStart(10, "0")} 00000 n \n`;
  pdf += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return Buffer.from(pdf, "latin1");
}

test.describe("split", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-split-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  test("the pages chosen are a PDF of their own, which opens with those pages (B2-06)", async ({ launch }) => {
    const source = path.join(folder, "source.pdf");
    copyFileSync(corpus("benign/multi-page-10.pdf"), source);
    const page = await launch(source);
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.pdf }).check();
    await dialog.getByRole("textbox", { name: strings.print.pages }).fill("3-5, 7");
    await dialog.getByRole("button", { name: t.start }).click();

    const target = path.join(folder, "some.pdf");
    await answerFileDialog(page, { path: target });
    await expect(pageStatus(page)).toContainText(t.done(4));
    expect(readFileSync(target).subarray(0, 5).toString("latin1")).toBe("%PDF-");
    // The document it came from is as it was: no unsaved changes, and the file is not touched.
    await expect(page.getByRole("tab", { name: new RegExp(`^source\\.pdf\\s*${strings.tabs.unsaved}$`) })).toHaveCount(0);
    await quit(page);

    // The new file has the four pages, in order, and the keyword that was on page 7 of ten.
    const reopened = await launch(target);
    await expect(reopened.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");
    await expect(pageStatus(reopened)).toContainText(strings.statusBar.pageStatus(1, 4, strings.toolbar.fitWidth));
    await reopened.keyboard.press("Control+f");
    const input = reopened.getByRole("textbox", { name: strings.search.placeholder });
    await input.fill("Page 3 of 10");
    await input.press("Enter");
    await expect(reopened.locator("[data-highlights] polygon")).not.toHaveCount(0);
    await input.fill("needle");
    await input.press("Enter");
    await expect(reopened.locator("[data-highlights] polygon")).not.toHaveCount(0);
    await input.fill("Page 6 of 10");
    await input.press("Enter");
    await expect(reopened.locator("[data-highlights] polygon")).toHaveCount(0);
  });

  test("so many pages to a file go to the chosen folder, named by their pages (B2-06)", async ({ launch }) => {
    const source = path.join(folder, "report.pdf");
    copyFileSync(corpus("benign/multi-page-10.pdf"), source);
    const out = path.join(folder, "parts");
    mkdirSync(out);
    const page = await launch(source);
    const dialog = await openExport(page);
    const perFile = dialog.getByRole("textbox", { name: t.perFile });
    await perFile.fill("4");
    await expect(dialog.getByRole("radio", { name: t.pdfEvery })).toBeChecked();
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: out });
    await expect(pageStatus(page)).toContainText(t.splitDone(3, 10));
    expect(readdirSync(out).sort()).toEqual(["report-p1-4.pdf", "report-p5-8.pdf", "report-p9-10.pdf"]);
    expect(existsSync(path.join(out, "report-p9-10.pdf"))).toBe(true);
    await quit(page);

    const last = await launch(path.join(out, "report-p9-10.pdf"));
    await expect(last.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");
    await expect(pageStatus(last)).toContainText(strings.statusBar.pageStatus(1, 2, strings.toolbar.fitWidth));
  });

  test("each top-level bookmark is a file named by its title, and no page is lost (B11-01)", async ({ launch }) => {
    const source = path.join(folder, "book.pdf");
    copyFileSync(corpus("benign/outline-3-levels.pdf"), source);
    const out = path.join(folder, "chapters");
    mkdirSync(out);
    const page = await launch(source);
    const dialog = await openExport(page);
    const byBookmark = dialog.getByRole("radio", { name: t.pdfByBookmark });
    await expect(byBookmark).toBeEnabled();
    await byBookmark.check();
    await expect(dialog.getByRole("textbox", { name: strings.print.pages })).toBeDisabled();
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: out });
    await expect(pageStatus(page)).toContainText(t.splitDone(3, 6));
    // The nested bookmarks start no file of their own.
    expect(readdirSync(out).sort()).toEqual(["1-Chapter 1.pdf", "2-Chapter 2.pdf", "3-Appendix.pdf"]);
    await quit(page);

    const second = await launch(path.join(out, "2-Chapter 2.pdf"));
    await expect(second.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");
    await expect(pageStatus(second)).toContainText(strings.statusBar.pageStatus(1, 2, strings.toolbar.fitWidth));
  });

  test("the buttons and what went wrong are in sight in the smallest window (B11-01)", async ({ launch }) => {
    const page = await launch(corpus("benign/outline-3-levels.pdf"));
    await page.setViewportSize({ width: 800, height: 600 });
    const dialog = await openExport(page);
    const start = dialog.getByRole("button", { name: t.start });
    await expect(start).toBeInViewport({ ratio: 1 });
    // The choice with the most text below it, then an error.
    await dialog.getByRole("radio", { name: t.docx }).check();
    await expect(start).toBeInViewport({ ratio: 1 });
    await dialog.getByRole("textbox", { name: t.maxSize }).fill("0");
    await start.click();
    await expect(dialog.getByRole("alert")).toBeInViewport({ ratio: 1 });
    await expect(start).toBeInViewport({ ratio: 1 });
    await expect(dialog.getByRole("heading", { name: t.title })).toBeInViewport({ ratio: 1 });
    // The last choice can be scrolled to.
    const pages = dialog.getByRole("textbox", { name: strings.print.pages });
    await pages.scrollIntoViewIfNeeded();
    await expect(pages).toBeInViewport({ ratio: 1 });
    // Opened again, it has the format chosen last, wherever the focus goes at first.
    await dialog.getByRole("radio", { name: t.pdfByBookmark }).check();
    await dialog.getByRole("button", { name: t.cancel }).click();
    await expect(dialog).toBeHidden();
    await openExport(page);
    await expect(dialog.getByRole("radio", { name: t.pdfByBookmark })).toBeChecked();
  });

  test("files split by size are no larger on the disk than asked (B11-01)", async ({ launch }) => {
    const source = path.join(folder, "report.pdf");
    writeFileSync(source, picturesPdf(12));
    const out = path.join(folder, "parts");
    mkdirSync(out);
    const page = await launch(source);
    const dialog = await openExport(page);
    await dialog.getByRole("textbox", { name: t.maxSize }).fill("0.1");
    await expect(dialog.getByRole("radio", { name: t.pdfBySize })).toBeChecked();
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: out });
    await expect(dialog).toBeHidden({ timeout: 60_000 });
    const files = readdirSync(out);
    await expect(pageStatus(page)).toContainText(t.splitDone(files.length, 12));
    // Several files, each named by its pages, which follow one another from the first to the last.
    expect(files.length).toBeGreaterThan(1);
    const spans = files
      .map((name) => {
        const [, first, last] = /^report-p(\d+)(?:-(\d+))?\.pdf$/.exec(name)!;
        return [Number(first), Number(last ?? first)] as const;
      })
      .sort((a, b) => a[0] - b[0]);
    expect(spans[0]![0]).toBe(1);
    expect(spans.at(-1)![1]).toBe(12);
    spans.slice(1).forEach(([first], index) => expect(first).toBe(spans[index]![1] + 1));
    for (const name of files) {
      expect(statSync(path.join(out, name)).size, name).toBeLessThanOrEqual(0.1 * 1024 * 1024);
    }
  });

  test("the pages chosen in the thumbnails are offered to be saved as a file (B2-06)", async ({ launch }) => {
    const source = path.join(folder, "source.pdf");
    copyFileSync(corpus("benign/multi-page-10.pdf"), source);
    const page = await launch(source);
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
    await page.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
    const thumb = (number: number) => page.getByRole("option", { name: strings.canvas.page(number) });
    await thumb(2).click();
    await thumb(4).click({ modifiers: ["Shift"] });
    await thumb(4).click({ button: "right" });
    await page.getByRole("menuitem", { name: new RegExp(`^${strings.pages.saveSelected}`) }).click();

    const dialog = page.getByRole("dialog", { name: t.title });
    await expect(dialog.getByRole("radio", { name: t.pdf })).toBeChecked();
    await expect(dialog.getByRole("textbox", { name: strings.print.pages })).toHaveValue("2-4");
    await dialog.getByRole("button", { name: t.start }).click();
    const target = path.join(folder, "chosen.pdf");
    await answerFileDialog(page, { path: target });
    await expect(pageStatus(page)).toContainText(t.done(3));
    expect(existsSync(target)).toBe(true);
  });
});
