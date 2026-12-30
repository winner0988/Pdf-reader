// Exporting (B2-04, #111) in the real app. The page only says what to export; the main process
// shows the system's save or folder dialog (answered here through UI Automation) and writes the
// files.
import { createHash } from "node:crypto";
import {
  copyFileSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, closeMessageBox, corpus, expect, test } from "./app";
import { storedFiles } from "./zip";

const t = strings.export;
const sha256 = (file: string) => createHash("sha256").update(readFileSync(file)).digest("hex");

async function openExport(page: Page) {
  await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute("data-state", "ready");
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: new RegExp(`^${strings.menu.export}`) }).click();
  return page.getByRole("dialog", { name: t.title });
}

test.describe("export", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-export-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("the text goes to the file chosen in the save dialog", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "exported.txt");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(1));
    // What the dialog showed and what the folder holds, should the file be elsewhere.
    expect(existsSync(file), `${dialogReport}\nthe folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    const text = readFileSync(file, "utf8");
    expect(text).toContain("Privacy-first PDF Reader");
    expect(text).toContain("隱私優先的 PDF 閱讀器");
    expect(text.endsWith("\f")).toBe(true);
    // Written whole: no temporary file is left behind.
    expect(readdirSync(folder)).toEqual(["exported.txt"]);
  });

  test("a Word document goes to the file chosen: a package with the words of the page in well-formed XML (B3-02, #877)", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.docx }).check();
    // Both layout options and their descriptions appear; keep-layout is checked by default.
    await expect(dialog).toContainText(t.docxNote);
    await expect(dialog.getByRole("radio", { name: t.docxKeepLayout })).toBeChecked();
    await expect(dialog.getByRole("radio", { name: t.docxTextOnly })).not.toBeChecked();
    await expect(dialog).toContainText(t.docxKeepLayoutNote);
    await expect(dialog).toContainText(t.docxTextOnlyNote);
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "exported.docx");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(1));
    expect(existsSync(file), `${dialogReport}
the folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    // Written whole: no temporary file is left behind.
    expect(readdirSync(folder)).toEqual(["exported.docx"]);

    const parts = storedFiles(readFileSync(file));
    expect(Object.keys(parts)).toEqual([
      "[Content_Types].xml",
      "_rels/.rels",
      "word/document.xml",
      "word/styles.xml",
      "word/settings.xml",
      "word/_rels/document.xml.rels",
    ]);
    // Every part is XML the browser's own parser takes, and the words are in the document, in both
    // scripts, in the paragraphs of one section.
    const report = await page.evaluate((texts: Record<string, string>) => {
      const problems: string[] = [];
      for (const [name, text] of Object.entries(texts)) {
        const document = new DOMParser().parseFromString(text, "application/xml");
        if (document.getElementsByTagName("parsererror").length > 0) problems.push(name);
      }
      const main = new DOMParser().parseFromString(texts["word/document.xml"]!, "application/xml");
      const w = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
      const paragraphs = [...main.getElementsByTagNameNS(w, "p")].map((paragraph) =>
        [...paragraph.getElementsByTagNameNS(w, "t")].map((run) => run.textContent).join(""),
      );
      return { problems, paragraphs, sections: main.getElementsByTagNameNS(w, "sectPr").length };
    }, Object.fromEntries(Object.entries(parts).map(([name, data]) => [name, data.toString("utf8")])));
    expect(report.problems).toEqual([]);
    expect(report.paragraphs).toEqual(["Privacy-first PDF Reader", "隱私優先的 PDF 閱讀器"]);
    expect(report.sections).toBe(1);
  });

  test("Word export keeps tables by default and drops them when text-only is selected (#877)", async ({ launch }) => {
    const page = await launch(corpus("benign/docx-bordered-table.pdf"));

    // Default: keep layout (editable) -> native Word table.
    const dialog1 = await openExport(page);
    await dialog1.getByRole("radio", { name: t.docx }).check();
    await expect(dialog1.getByRole("radio", { name: t.docxKeepLayout })).toBeChecked();
    await dialog1.getByRole("button", { name: t.start }).click();
    const layoutFile = path.join(folder, "bordered-layout.docx");
    await answerFileDialog(page, { path: layoutFile });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(2));
    const layoutXml = storedFiles(readFileSync(layoutFile))["word/document.xml"]!.toString("utf8");
    expect(layoutXml).toContain("<w:tbl>");
    expect(layoutXml).toContain("<w:gridSpan w:val=\"3\"/>");
    expect(layoutXml).toContain("Total Approved Budget");

    // Switch to text-only -> no w:tbl, all words preserved.
    const dialog2 = await openExport(page);
    await dialog2.getByRole("radio", { name: t.docx }).check();
    await dialog2.getByRole("radio", { name: t.docxTextOnly }).check();
    await dialog2.getByRole("button", { name: t.start }).click();
    const textOnlyFile = path.join(folder, "bordered-text-only.docx");
    await answerFileDialog(page, { path: textOnlyFile });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(2));
    const textOnlyXml = storedFiles(readFileSync(textOnlyFile))["word/document.xml"]!.toString("utf8");
    expect(textOnlyXml).not.toContain("<w:tbl>");
    expect(textOnlyXml).toContain("Total Approved Budget");
  });

  test("the tables go to an Excel workbook: a sheet each, with merged cells and numbers (#964)", async ({ launch }) => {
    const page = await launch(corpus("benign/docx-bordered-table.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.xlsx }).check();
    await expect(dialog).toContainText(t.xlsxNote);
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "exported.xlsx");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(2));
    expect(existsSync(file), `${dialogReport}\nthe folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    // Written whole: no temporary file is left behind.
    expect(readdirSync(folder)).toEqual(["exported.xlsx"]);

    const parts = storedFiles(readFileSync(file));
    expect(Object.keys(parts)).toEqual([
      "[Content_Types].xml",
      "_rels/.rels",
      "xl/workbook.xml",
      "xl/_rels/workbook.xml.rels",
      "xl/styles.xml",
      "xl/sharedStrings.xml",
      "xl/worksheets/sheet1.xml",
      "xl/worksheets/sheet2.xml",
    ]);
    // Read with the browser's own XML parser, as a spreadsheet would: each cell's value by its name.
    const report = await page.evaluate((texts: Record<string, string>) => {
      const parse = (name: string) => new DOMParser().parseFromString(texts[name]!, "application/xml");
      const all = (document: Document, tag: string) => [...document.getElementsByTagNameNS("*", tag)];
      const problems = Object.keys(texts).filter((name) => all(parse(name), "parsererror").length > 0);
      const strings = all(parse("xl/sharedStrings.xml"), "si").map((item) => item.textContent);
      const sheets = [1, 2].map((number) => {
        const sheet = parse(`xl/worksheets/sheet${number}.xml`);
        const cells = all(sheet, "c").map((cell) => {
          const value = cell.textContent ?? "";
          return [cell.getAttribute("r"), cell.getAttribute("t") === "s" ? strings[Number(value)] : Number(value)];
        });
        return {
          cells: Object.fromEntries(cells) as Record<string, string | number>,
          merged: all(sheet, "mergeCell").map((merge) => merge.getAttribute("ref")),
          formulas: all(sheet, "f").length,
        };
      });
      const names = all(parse("xl/workbook.xml"), "sheet").map((sheet) => sheet.getAttribute("name"));
      return { problems, names, sheets };
    }, Object.fromEntries(Object.entries(parts).map(([name, data]) => [name, data.toString("utf8")])));
    expect(report.problems).toEqual([]);
    expect(report.names).toEqual(["第 1 頁", "第 2 頁"]);
    expect(report.sheets.map((sheet) => sheet.merged)).toEqual([["A5:C5"], ["A2:A3"]]);
    expect(report.sheets.map((sheet) => sheet.formulas)).toEqual([0, 0]);
    expect(report.sheets[0]!.cells).toMatchObject({ A1: "Item", C2: 4, D2: "$3,200", A5: "Total Approved Budget" });
    expect(report.sheets[1]!.cells).toMatchObject({ A2: "APAC", B3: "Tokyo" });
  });

  test("pages without a table give no workbook, and the dialog says why (#964)", async ({ launch }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.xlsx }).check();
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: path.join(folder, "exported.xlsx") });
    await expect(dialog.getByRole("alert")).toHaveText(t.noTables);
    expect(readdirSync(folder)).toEqual([]);
  });

  test("Markdown goes to the file chosen: each page's words as text, after a comment saying which page (#855)", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.markdown }).check();
    await expect(dialog).toContainText(t.markdownNote);
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "exported.md");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(1));
    expect(existsSync(file), `${dialogReport}\nthe folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    // Written whole: no temporary file is left behind.
    expect(readdirSync(folder)).toEqual(["exported.md"]);

    const bytes = readFileSync(file);
    // UTF-8 without a byte order mark, \n line ends, ending in one.
    expect([...bytes.subarray(0, 3)]).not.toEqual([0xef, 0xbb, 0xbf]);
    const text = bytes.toString("utf8");
    expect(text).not.toContain("\r");
    expect(text.endsWith("\n") && !text.endsWith("\n\n")).toBe(true);
    expect(text.startsWith("<!-- 第 1 頁 -->\n\n")).toBe(true);
    // Each block is a paragraph or a heading of its own, in reading order; "-" needs no escape
    // inside a line.
    const blocks = text.trimEnd().split("\n\n").slice(1);
    expect(blocks.map((block) => block.replace(/^#{1,3} /, ""))).toEqual([
      "Privacy-first PDF Reader",
      "隱私優先的 PDF 閱讀器",
    ]);
  });

  /** A data folder whose settings choose English for OCR and leave recognising to the user. */
  function manualOcr(): string {
    const data = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-export-ocr-"));
    const settings = { version: 1, theme: "system", recordRecentFiles: true, ocrAuto: false, ocrLanguage: "eng" };
    writeFileSync(path.join(data, "settings.json"), JSON.stringify(settings));
    return data;
  }

  test("Markdown of a scan has its text recognised first, even with OCR left to the user, and says it may be wrong (#855)", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/scanned-text.pdf"), { dataDir: manualOcr() });
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.markdown }).check();
    await expect(dialog.getByRole("checkbox", { name: t.recogniseScans })).toBeChecked();
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "scan.md");
    const dialogReport = await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(1), { timeout: 120_000 });
    expect(existsSync(file), `${dialogReport}\nthe folder holds: ${readdirSync(folder).join(", ")}`).toBe(true);
    expect(readdirSync(folder)).toEqual(["scan.md"]);
    const text = readFileSync(file, "utf8");
    expect(text.startsWith("<!-- 第 1 頁：OCR 辨識，可能有誤 -->\n\n"), text).toBe(true);
    expect(text).toContain("PRIVACY FIRST");
    expect(text).toContain("SECRET PAPER");
    // The tab heard of the page as if it had recognised it itself.
    await expect(page.getByTestId("ocr-note")).toHaveText(strings.ocr.pageNote, { timeout: 15_000 });
  });

  test("Markdown of a scan, told not to recognise it, has a line saying so and the user is told (#855)", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/scanned-text.pdf"), { dataDir: manualOcr() });
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.markdown }).check();
    await dialog.getByRole("checkbox", { name: t.recogniseScans }).uncheck();
    await dialog.getByRole("button", { name: t.start }).click();

    const file = path.join(folder, "scan.md");
    await answerFileDialog(page, { path: file });
    await expect(page.getByRole("contentinfo")).toContainText(t.doneWithScans(1, 1));
    expect(readFileSync(file, "utf8")).toBe("<!-- 第 1 頁 -->\n\n（第 1 頁是掃描頁，沒有辨識出文字）\n");
    await expect(page.getByTestId("ocr-note")).toHaveCount(0);
  });

  test("page images go to the chosen folder, one PNG per page at the chosen resolution", async ({ launch }) => {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.png }).check();
    await dialog.getByRole("combobox", { name: t.resolution }).selectOption("72");
    await dialog.getByRole("textbox", { name: strings.print.pages }).fill("2-3");
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: folder });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(2));
    for (const pageNumber of [2, 3]) {
      const png = readFileSync(path.join(folder, `multi-page-10-p${pageNumber}.png`));
      expect([...png.subarray(0, 8)]).toEqual([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
      // IHDR width: a Letter page is 612 points, 612 pixels at 72 dpi.
      expect(png.readUInt32BE(16)).toBe(612);
    }
    // Only the chosen pages, and no temporary files.
    expect(readdirSync(folder).sort()).toEqual(["multi-page-10-p2.png", "multi-page-10-p3.png"]);
  });

  test("page images can be JPG files instead (#111)", async ({ launch }) => {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("radio", { name: t.jpg }).check();
    await dialog.getByRole("combobox", { name: t.resolution }).selectOption("150");
    await dialog.getByRole("radio", { name: strings.print.current(1) }).check();
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, { path: folder });
    await expect(page.getByRole("contentinfo")).toContainText(t.done(1));
    const jpeg = readFileSync(path.join(folder, "multi-page-10-p1.jpg"));
    expect([...jpeg.subarray(0, 3)]).toEqual([0xff, 0xd8, 0xff]);
    // It opens, here in the WebView: a Letter page at 150 dpi is 1275 by 1650 pixels.
    const size = await page.evaluate(async (base64) => {
      const image = new Image();
      image.src = `data:image/jpeg;base64,${base64}`;
      await image.decode();
      return [image.naturalWidth, image.naturalHeight];
    }, jpeg.toString("base64"));
    expect(size).toEqual([1275, 1650]);
    expect(readdirSync(folder)).toEqual(["multi-page-10-p1.jpg"]);
  });

  test("nothing is written when the save dialog is cancelled", async ({ launch }) => {
    const page = await launch(corpus("benign/single-page.pdf"));
    const dialog = await openExport(page);
    await dialog.getByRole("button", { name: t.start }).click();

    await answerFileDialog(page, "cancel");
    // The export dialog stays for another try, and nothing was exported.
    await expect(dialog.getByRole("button", { name: t.start })).toBeEnabled();
    await expect(dialog.getByRole("status")).toHaveCount(0);
  });

  test("exporting as text cannot replace the document's own file (#423)", async ({ launch }) => {
    const original = path.join(folder, "sample.pdf");
    copyFileSync(corpus("benign/mixed-text-zh-en.pdf"), original);
    const beforeHash = sha256(original);
    const beforeSize = statSync(original).size;

    const page = await launch(original);
    const dialog = await openExport(page);
    await dialog.getByRole("button", { name: t.start }).click();

    // Selecting the document's own file in the save dialog is refused.
    await answerFileDialog(page, { path: original });
    const message = await closeMessageBox(page);
    expect(message).toContain("請選擇其他檔案");

    // The save dialog is shown again; cancelling it leaves the original file untouched.
    await answerFileDialog(page, "cancel");
    expect(statSync(original).size).toBe(beforeSize);
    expect(sha256(original)).toBe(beforeHash);
  });
});
