// Attachments (B3-20, ADR 0025) in the real app:
// Attachments are listed with their genuine extensions, can be saved to disk,
// receive the Mark of the Web (Zone.Identifier stream), and dangerous executable types
// require confirmation before saving.
// A file is attached and an attachment deleted (B14-01): both can be undone, and the saved file has
// the one byte for byte and nothing of the other.
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, test } from "./app";

const t = strings.attachments;

test.describe("attachments", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-attachments-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true });
  });

  test("saving a plain text attachment preserves content and writes Zone.Identifier", async ({
    launch,
  }) => {
    const file = corpus("benign/attachment-text.pdf");
    const page = await launch(file);

    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    // Switch to attachments tab in sidebar
    await page.getByRole("tab", { name: strings.sidebar.attachmentsTab }).click();
    await expect(page.getByTestId("attachments-panel")).toBeVisible();
    await expect(page.getByText("sample.txt")).toBeVisible();
    await expect(page.getByTestId("attachment-extension")).toHaveText(".txt");

    // Click Save As
    const dest = path.join(folder, "sample.txt");
    await page.getByTestId("save-attachment-button").click();
    await answerFileDialog(page, { path: dest });
    await expect(page.getByTestId("attachments-notice")).toHaveText(t.saveSuccess);

    // Verify saved content
    const content = readFileSync(dest, "utf-8");
    expect(content).toBe("This is a benign text file attachment.\n");

    // Verify Mark of the Web Zone.Identifier ADS
    const zoneContent = readFileSync(`${dest}:Zone.Identifier`, "utf-8");
    expect(zoneContent).toContain("[ZoneTransfer]");
    expect(zoneContent).toContain("ZoneId=3");
  });

  test("saving dangerous attachment requires confirmation before showing file dialog", async ({
    launch,
  }) => {
    const file = corpus("malicious/attachment-exe.pdf");
    const page = await launch(file);

    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    // Switch to attachments tab
    await page.getByRole("tab", { name: strings.sidebar.attachmentsTab }).click();
    await expect(page.getByTestId("attachments-panel")).toBeVisible();
    await expect(page.getByText("payload.exe")).toBeVisible();
    await expect(page.getByTestId("attachment-dangerous")).toBeVisible();

    // Click Save As
    await page.getByTestId("save-attachment-button").click();

    // Danger confirmation dialog must appear
    const dialog = page.getByTestId("danger-confirm-dialog");
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText(t.dangerConfirm.title);

    // Confirm save
    const dest = path.join(folder, "payload.exe");
    await dialog.getByTestId("danger-confirm-button").click();
    await answerFileDialog(page, { path: dest });
    await expect(page.getByTestId("attachments-notice")).toHaveText(t.saveSuccess);

    // Verify saved file has Zone.Identifier
    const zoneContent = readFileSync(`${dest}:Zone.Identifier`, "utf-8");
    expect(zoneContent).toContain("[ZoneTransfer]");
    expect(zoneContent).toContain("ZoneId=3");
  });

  test("a file is attached, saved with the document and deleted again (B14-01)", async ({ launch }) => {
    const file = path.join(folder, "report.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const bytes = Buffer.from(Array.from({ length: 5000 }, (_, index) => (index * 7) % 256));
    const source = path.join(folder, "量測資料.csv");
    writeFileSync(source, bytes);
    const page = await launch(file);
    await page.getByRole("tab", { name: strings.sidebar.attachmentsTab }).click();
    await expect(page.getByText(t.empty)).toBeVisible();

    // Nothing is chosen: nothing happens.
    const add = page.getByRole("button", { name: t.add });
    await add.click();
    await answerFileDialog(page, "cancel");
    await expect(add).toHaveAttribute("aria-disabled", "false");
    await expect(page.getByText(t.empty)).toBeVisible();

    await add.click();
    await answerFileDialog(page, { path: source });
    const items = page.getByTestId("attachment-item");
    await expect(items).toHaveCount(1);
    await expect(items).toContainText("量測資料.csv");
    await expect(page.getByTestId("attachments-notice")).toHaveText(t.added("量測資料.csv"));
    await expect(add).toBeFocused();
    await page.keyboard.press("Control+z");
    await expect(page.getByText(t.empty)).toBeVisible();
    await expect(page.getByTestId("attachments-notice")).toHaveCount(0);
    await page.keyboard.press("Control+y");
    await expect(items).toHaveCount(1);

    await page.keyboard.press("Control+s");
    await expect(page.getByText(strings.saving.saved)).toBeVisible();
    const withIt = readFileSync(file);
    expect(withIt.includes(bytes)).toBe(true);
    // Only the file and its name: not where it was.
    expect(withIt.includes(path.basename(folder))).toBe(false);

    // Out again, as it went in.
    const copy = path.join(folder, "copy.csv");
    await page.getByTestId("save-attachment-button").click();
    await answerFileDialog(page, { path: copy });
    await expect(page.getByTestId("attachments-notice")).toHaveText(t.saveSuccess);
    expect(readFileSync(copy).equals(bytes)).toBe(true);

    await page.getByRole("button", { name: t.deleteLabel("量測資料.csv") }).click();
    const dialog = page.getByTestId("delete-attachment-dialog");
    await expect(dialog).toContainText(t.deleteConfirm.message("量測資料.csv"));
    await dialog.getByRole("button", { name: t.deleteConfirm.confirm }).click();
    await expect(page.getByText(t.empty)).toBeVisible();
    await expect(add).toBeFocused();
    await page.keyboard.press("Control+s");
    await expect.poll(() => readFileSync(file).includes(bytes)).toBe(false);
    expect(readFileSync(file).includes("EmbeddedFile")).toBe(false);
  });
});
