// Editing a line of existing page text in place (B7-13, Issue #750, ADR 0036).
// Changes "Alpha Corp" to "Delta Corp" in a clause of `benign/contract-v1.pdf`, checks search, undo
// and redo before saving, saves a copy, reopens it, and checks that the other lines are still there.
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, quit, test } from "./app";

const t = strings.editText;
const OLD = "Clause 1. Parties: This Agreement is entered into between Alpha Corp and Beta LLC.";
const NEW = "Clause 1. Parties: This Agreement is entered into between Delta Corp and Beta LLC.";
const NEXT_LINE = "Clause 2. Scope: The contractor shall provide consulting services for twelve months.";
// Lines the edit must leave alone: the rest of page 1 and a line of page 2.
const KEPT = ["SERVICE AGREEMENT", "Clause 2. Scope", "Clause 3. Compensation", "Governing Law"];

/** Opens the search bar, checks how often each term is found, and closes the bar again. */
async function expectFound(page: Page, terms: Record<string, boolean>): Promise<void> {
  await page.keyboard.press("Control+f");
  const search = page.getByRole("search", { name: strings.search.label });
  const input = search.getByRole("textbox", { name: strings.search.placeholder });
  const status = search.getByRole("status");
  for (const [term, found] of Object.entries(terms)) {
    await input.fill(term);
    await expect(status).toHaveText(found ? strings.search.count(1, 1) : strings.search.noResults(term));
  }
  await page.keyboard.press("Escape");
}

async function openEditText(page: Page): Promise<void> {
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: strings.menu.editPageText }).click();
  await expect(page.getByRole("region", { name: t.modeLabel })).toBeVisible();
}

function lineButton(page: Page, text: string) {
  return page.getByRole("button", { name: t.lineLabel(text), exact: true });
}

test.describe("editing page text (#750, B7-13)", () => {
  let folder: string;

  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-edit-text-"));
  });

  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  test("replaces a line in place, undoes and redoes it, and keeps it after saving a copy", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/contract-v1.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
      "data-state",
      "ready",
    );

    await openEditText(page);
    await lineButton(page, OLD).click();
    await expect(page.getByText(t.notice)).toBeVisible();
    const editor = page.getByRole("textbox", { name: t.editorLabel });
    await expect(editor).toHaveValue(OLD);

    // The new name is narrower than the old one, so one Enter applies it with the line's own font.
    await editor.fill(NEW);
    await page.keyboard.press("Enter");
    await expect(editor).toHaveCount(0);
    await expect(lineButton(page, NEW)).toBeVisible();
    await expect(lineButton(page, OLD)).toHaveCount(0);

    await page.getByRole("region", { name: t.modeLabel }).getByRole("button", { name: t.exitMode }).click();
    await expect(page.getByRole("region", { name: t.modeLabel })).toHaveCount(0);
    await expect(lineButton(page, NEW)).toHaveCount(0);

    // The page's own text changed: search finds the new name and not the old one.
    await expectFound(page, { "Delta Corp": true, "Alpha Corp": false, "Beta LLC": true });

    await page.keyboard.press("Control+z");
    await expectFound(page, { "Alpha Corp": true, "Delta Corp": false });

    await page.keyboard.press("Control+y");
    await expectFound(page, { "Delta Corp": true, "Alpha Corp": false });

    // Save to a separate copy so the tracked corpus file is untouched.
    const copy = path.join(folder, "edited-text.pdf");
    await page.keyboard.press("Control+Shift+S");
    const report = await answerFileDialog(page, { path: copy });
    // The dialog is answered before the copy is written: read it only once 已儲存 shows (#893).
    await expect(page.getByRole("contentinfo"), report).toContainText(strings.saving.saved);
    expect(readFileSync(copy).subarray(0, 5).toString(), report).toBe("%PDF-");

    await quit(page);

    const reopened = await launch(copy);
    await expect(reopened.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
      "data-state",
      "ready",
    );
    await expectFound(reopened, {
      "Delta Corp": true,
      "Alpha Corp": false,
      "Beta LLC": true,
      ...Object.fromEntries(KEPT.map((term) => [term, true])),
    });

    // The written line can be edited again, and its neighbours are still listed as they were.
    await openEditText(reopened);
    await expect(lineButton(reopened, NEW)).toBeVisible();
    await expect(lineButton(reopened, NEXT_LINE)).toBeVisible();
  });

  test("replaces a line on a scanned page with a text layer and keeps it after saving a copy (#751)", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/scanned-text-layer-jpeg.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
      "data-state",
      "ready",
    );

    await openEditText(page);
    await lineButton(page, "Invoice 2026").click();
    await expect(page.getByText(t.scannedBackgroundHint)).toBeVisible();
    await expect(page.getByRole("combobox", { name: t.font })).toBeVisible();

    const editor = page.getByRole("textbox", { name: t.editorLabel });
    await expect(editor).toHaveValue("Invoice 2026");
    await editor.fill("Invoice 2027");

    // First Enter prepares a substituted installed font and keeps the editor open.
    await page.keyboard.press("Enter");
    await expect(page.locator("[data-edit-text-notes]")).toContainText("已替代：");
    await expect(editor).toBeEnabled();

    // Second Enter applies the edit.
    await page.keyboard.press("Enter");
    await expect(editor).toHaveCount(0);
    await expect(lineButton(page, "Invoice 2027")).toBeVisible();
    await expect(lineButton(page, "Invoice 2026")).toHaveCount(0);

    await page.getByRole("region", { name: t.modeLabel }).getByRole("button", { name: t.exitMode }).click();
    await expectFound(page, { "Invoice 2027": true, "Invoice 2026": false, "Total due 100": true });

    const copy = path.join(folder, "edited-scanned-text.pdf");
    await page.keyboard.press("Control+Shift+S");
    const report = await answerFileDialog(page, { path: copy });
    // The dialog is answered before the copy is written: read it only once 已儲存 shows (#893).
    await expect(page.getByRole("contentinfo"), report).toContainText(strings.saving.saved);
    expect(readFileSync(copy).subarray(0, 5).toString(), report).toBe("%PDF-");

    await quit(page);

    const reopened = await launch(copy);
    await expect(reopened.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
      "data-state",
      "ready",
    );
    await expectFound(reopened, { "Invoice 2027": true, "Invoice 2026": false, "Total due 100": true });
  });

  test("recognises a scanned page, edits one line, and saves the other recognised line as searchable text (#751)", async ({
    launch,
  }) => {
    // Strip the 3 Tr lines from benign/scanned-text-layer-1bit.pdf with same-length ASCII spaces
    // (preserving xref offsets and stream /Length) to get a 1-bit Flate scan with NO text layer.
    const scanBytes = Buffer.from(readFileSync(corpus("benign/scanned-text-layer-1bit.pdf")));
    for (const needle of [
      "BT /F1 21 Tf 3 Tr 72 678 Td (PRIVACY FIRST) Tj ET",
      "BT /F1 21 Tf 3 Tr 72 598 Td (SECRET PAPER) Tj ET",
    ]) {
      const idx = scanBytes.indexOf(needle);
      expect(idx).toBeGreaterThan(-1);
      scanBytes.fill(0x20, idx, idx + needle.length);
    }
    const scanOnly = path.join(folder, "scan-only-1bit.pdf");
    writeFileSync(scanOnly, scanBytes);

    const ocrDataDir = path.join(folder, "ocr-data");
    mkdirSync(ocrDataDir, { recursive: true });
    writeFileSync(
      path.join(ocrDataDir, "settings.json"),
      JSON.stringify({ version: 1, theme: "system", recordRecentFiles: true, ocrAuto: true, ocrLanguage: "eng" }),
    );

    const page = await launch(scanOnly, { dataDir: ocrDataDir });
    await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");
    await expect(page.getByTestId("ocr-note")).toHaveText(strings.ocr.pageNote, { timeout: 60_000 });

    await openEditText(page);
    await lineButton(page, "PRIVACY FIRST").click();
    await expect(page.getByText(t.scannedBackgroundHint)).toBeVisible();
    await expect(page.getByText(t.memoryOcrHint)).toBeVisible();

    const editor = page.getByRole("textbox", { name: t.editorLabel });
    await expect(editor).toHaveValue("PRIVACY FIRST");
    await editor.fill("PUBLIC NOTICE");

    // First Enter prepares a substituted installed font and keeps the editor open.
    await page.keyboard.press("Enter");
    await expect(page.locator("[data-edit-text-notes]")).toContainText("已替代：");
    await expect(editor).toBeEnabled();

    // Second Enter applies the edit and writes the other recognised line as an invisible 3 Tr layer.
    await page.keyboard.press("Enter");
    await expect(editor).toHaveCount(0);
    await expect(lineButton(page, "PUBLIC NOTICE")).toBeVisible();
    await expect(lineButton(page, "PRIVACY FIRST")).toHaveCount(0);

    await page.getByRole("region", { name: t.modeLabel }).getByRole("button", { name: t.exitMode }).click();
    await expectFound(page, { "PUBLIC NOTICE": true, "PRIVACY FIRST": false, "SECRET PAPER": true });

    const copy = path.join(folder, "edited-ocr-scan.pdf");
    await page.keyboard.press("Control+Shift+S");
    const report = await answerFileDialog(page, { path: copy });
    // The dialog is answered before the copy is written: read it only once 已儲存 shows (#893).
    await expect(page.getByRole("contentinfo"), report).toContainText(strings.saving.saved);
    expect(readFileSync(copy).subarray(0, 5).toString(), report).toBe("%PDF-");

    await quit(page);

    // Reopen with automatic OCR disabled to prove the other line was saved in the file's text layer.
    const manualDataDir = path.join(folder, "manual-data");
    mkdirSync(manualDataDir, { recursive: true });
    writeFileSync(
      path.join(manualDataDir, "settings.json"),
      JSON.stringify({ version: 1, theme: "system", recordRecentFiles: true, ocrAuto: false, ocrLanguage: "eng" }),
    );
    const reopened = await launch(copy, { dataDir: manualDataDir });
    await expect(reopened.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");
    await expect(reopened.getByTestId("ocr-note")).toHaveCount(0);
    await expectFound(reopened, { "PUBLIC NOTICE": true, "PRIVACY FIRST": false, "SECRET PAPER": true });
  });
});
