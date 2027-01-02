// Creating a PDF from files passed through File Explorer's context menu (`--create-pdf-from`,
// B5-13, #450): multiple separate launches are collected by the running instance into one batch,
// sorted by file name, saved via the shared save dialog, and opened as a new PDF tab. Unsupported
// files are skipped with a native explanation before saving (or without showing a save dialog if
// every file is skipped). The formats other than pictures (B10-03, #933) go one at a time: files
// that do not go together end in an explanation, and no PDF is made of any of them.
import { copyFileSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { strings as english } from "../../src/i18n/en";
import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, closeMessageBox, corpus, documentTabs, expect, launchAgainWithArgs, test } from "./app";

const t = strings.create;

test.describe("making a PDF from Explorer context menu (--create-pdf-from)", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-explorer-create-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("three separate --create-pdf-from launches are collected into one three-page PDF tab", async ({ launch }) => {
    const page = await launch();

    const img1 = path.join(folder, "1-first.jpg");
    const img2 = path.join(folder, "2-second.png");
    const img3 = path.join(folder, "10-third.jpg");
    copyFileSync(corpus("images/stamp-exif.jpg"), img1);
    copyFileSync(corpus("images/stamp-metadata.png"), img2);
    copyFileSync(corpus("images/stamp-exif.jpg"), img3);

    const startedAt = Date.now();
    launchAgainWithArgs(["--create-pdf-from", img3]);
    launchAgainWithArgs(["--create-pdf-from", img1]);
    launchAgainWithArgs(["--create-pdf-from", img2]);
    const elapsedMs = Date.now() - startedAt;
    console.log(`--- explorer-create: 3 launches took ${elapsedMs} ms ---`);

    // The collector waits 1.5 s after the last arrival, then shows the save dialog.
    const made = path.join(folder, "from-explorer.pdf");
    const report = await answerFileDialog(page, { path: made });

    await expect(page.getByRole("tab", { name: /from-explorer\.pdf/ })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByRole("img", { name: strings.canvas.page(3) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );
    await expect(page.getByRole("img", { name: strings.canvas.page(4) })).toHaveCount(0);
    await expect(documentTabs(page)).toHaveCount(1);

    const bytes = readFileSync(made);
    expect(bytes.subarray(0, 5).toString(), report).toBe("%PDF-");
    for (const private_ of ["Canon", "2023:07:04", "Exif", "Private-Author"]) {
      expect(bytes.includes(Buffer.from(private_)), private_).toBe(false);
    }
    expect(readdirSync(folder).sort()).toEqual(["1-first.jpg", "10-third.jpg", "2-second.png", "from-explorer.pdf"]);
  });

  test("an unsupported file is skipped with an explanation while valid images still become a PDF", async ({ launch }) => {
    const page = await launch();

    const img1 = path.join(folder, "a.jpg");
    const img2 = path.join(folder, "b.png");
    const unsupported = path.join(folder, "notes.md");
    copyFileSync(corpus("images/stamp-exif.jpg"), img1);
    copyFileSync(corpus("images/stamp-metadata.png"), img2);
    writeFileSync(unsupported, "not an image");

    launchAgainWithArgs(["--create-pdf-from", img1]);
    launchAgainWithArgs(["--create-pdf-from", unsupported]);
    launchAgainWithArgs(["--create-pdf-from", img2]);

    // Before the save dialog, a message box explains how many files were skipped and why.
    const skippedBox = await closeMessageBox(page);
    expect(skippedBox).toContain("部分檔案已略過");

    const made = path.join(folder, "partial.pdf");
    await answerFileDialog(page, { path: made });

    await expect(page.getByRole("tab", { name: /partial\.pdf/ })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByRole("img", { name: strings.canvas.page(2) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );
    await expect(page.getByRole("img", { name: strings.canvas.page(3) })).toHaveCount(0);
    await expect(page.getByRole("status").filter({ hasText: t.explorerDoneSkipped(2, 1) })).toBeVisible();
  });

  test("when every file is unsupported, a notice explains why and no save dialog opens", async ({ launch }) => {
    const page = await launch();

    const unsupported = path.join(folder, "only.md");
    writeFileSync(unsupported, "plain text");

    launchAgainWithArgs(["--create-pdf-from", unsupported]);

    const box = await closeMessageBox(page);
    expect(box).toContain("無法建立 PDF");
    await expect(documentTabs(page)).toHaveCount(0);
    expect(readdirSync(folder)).toEqual(["only.md"]);
  });

  // Every extension the installer registers besides the pictures', some of them not in lower case.
  for (const { name, source, office = false } of [
    { name: "page.html", source: "web-page.html" },
    { name: "Page.HTM", source: "web-page.html" },
    { name: "page.xhtml", source: "web-page.html" },
    { name: "notes.TXT", source: "text.txt" },
    { name: "book.Epub", source: "book.epub" },
    { name: "print.xps", source: "page.xps" },
    { name: "print.OXPS", source: "page.xps" },
    { name: "drawing.Svg", source: "picture.svg" },
    { name: "letter.DOCX", source: "letter.docx", office: true },
    { name: "sheet.xlsx", source: "sheet.xlsx", office: true },
    { name: "slides.Pptx", source: "slides.pptx", office: true },
  ]) {
    test(`${name} becomes a PDF that opens in a tab`, async ({ launch }) => {
      const page = await launch();
      const original = path.join(folder, name);
      copyFileSync(corpus(`sources/${source}`), original);
      launchAgainWithArgs(["--create-pdf-from", original]);

      if (office) {
        // The words of the in-app dialog, before the user says where the PDF goes.
        const experimental = await closeMessageBox(page);
        expect(experimental).toContain(t.experimentalTitle);
        expect(experimental).toContain(t.experimental);
      }
      const made = path.join(folder, "made.pdf");
      await answerFileDialog(page, { path: made });

      await expect(page.getByRole("tab", { name: /made\.pdf/ })).toHaveAttribute("aria-selected", "true");
      await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
        "data-state",
        "ready",
      );
      await expect(page.getByRole("status").filter({ hasText: t.done(1) })).toBeVisible();
      expect(readFileSync(made).subarray(0, 5).toString()).toBe("%PDF-");
      expect(readdirSync(folder).sort()).toEqual([name, "made.pdf"].sort());
      expect(readFileSync(original).equals(readFileSync(corpus(`sources/${source}`)))).toBe(true);
    });
  }

  test("files that do not go together end in an explanation, and the next one alone is made", async ({ launch }) => {
    const page = await launch();
    const picture = path.join(folder, "a.jpg");
    const text = path.join(folder, "b.txt");
    const letter = path.join(folder, "c.docx");
    const sheet = path.join(folder, "d.xlsx");
    copyFileSync(corpus("images/stamp-exif.jpg"), picture);
    copyFileSync(corpus("sources/text.txt"), text);
    copyFileSync(corpus("sources/letter.docx"), letter);
    copyFileSync(corpus("sources/sheet.xlsx"), sheet);
    const before = readdirSync(folder);

    // A picture and a text; two Office files. In one launch, so that they always arrive together.
    for (const files of [
      [picture, text],
      [letter, sheet],
    ]) {
      launchAgainWithArgs(["--create-pdf-from", ...files]);
      const box = await closeMessageBox(page);
      expect(box).toContain("這些檔案不能合在一起");
      expect(box).toContain("只有圖片可以合在一起建立 PDF");
      await expect(page.getByRole("status").filter({ hasText: /PDF|檔案/ })).toHaveCount(0);
      await expect(documentTabs(page)).toHaveCount(0);
      expect(readdirSync(folder)).toEqual(before);
    }

    // The next dialog is the save dialog of the next file: nothing was still waiting.
    launchAgainWithArgs(["--create-pdf-from", text]);
    await answerFileDialog(page, { path: path.join(folder, "text.pdf") });
    await expect(page.getByRole("tab", { name: /text\.pdf/ })).toHaveAttribute("aria-selected", "true");
    expect(readdirSync(folder)).toEqual([...before, "text.pdf"]);
  });

  test("a file that is not there is explained, alone and next to one that is", async ({ launch }) => {
    const page = await launch();
    const missing = path.join(folder, "missing.docx");
    launchAgainWithArgs(["--create-pdf-from", missing]);
    const alone = await closeMessageBox(page);
    expect(alone).toContain("無法建立 PDF");
    expect(alone).toContain("Word（DOCX）");
    await expect(documentTabs(page)).toHaveCount(0);
    expect(readdirSync(folder)).toEqual([]);

    const text = path.join(folder, "text.txt");
    copyFileSync(corpus("sources/text.txt"), text);
    launchAgainWithArgs(["--create-pdf-from", missing, text]);
    const skipped = await closeMessageBox(page);
    expect(skipped).toContain("部分檔案已略過");
    expect(skipped).toContain("接下來會用剩下的 1 個檔案建立 PDF");
    await answerFileDialog(page, { path: path.join(folder, "text.pdf") });
    await expect(page.getByRole("tab", { name: /text\.pdf/ })).toHaveAttribute("aria-selected", "true");
    await expect(page.getByRole("status").filter({ hasText: t.explorerDoneSkipped(1, 1) })).toBeVisible();
  });

  test("in English, an Office file is explained too, and closing the save dialog makes nothing", async ({ launch }) => {
    const page = await launch(undefined, { systemLanguage: "en" });
    const letter = path.join(folder, "letter.docx");
    copyFileSync(corpus("sources/letter.docx"), letter);
    launchAgainWithArgs(["--create-pdf-from", letter]);

    const experimental = await closeMessageBox(page);
    expect(experimental).toContain(english.create.experimentalTitle);
    expect(experimental).toContain(english.create.experimental);
    await expect(page.getByRole("status").filter({ hasText: english.create.explorerCreating(1) })).toBeVisible();
    await answerFileDialog(page, "cancel");
    await expect(page.getByRole("status").filter({ hasText: english.create.explorerCreating(1) })).toHaveCount(0);
    await expect(documentTabs(page)).toHaveCount(0);
    expect(readdirSync(folder)).toEqual(["letter.docx"]);
  });
});
