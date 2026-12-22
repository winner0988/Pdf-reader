// Filling in a form (B2-09) in the real app: every kind of field of a sample form is filled in and
// the document saved as a copy; the copy opens again with the values. A field with scripts says
// that they do not run. Flattening turns the fields into page content, which is saved as another
// file, and the values are still on its page.
import { copyFileSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, appRunning, closeAppWindow, corpus, expect, quit, test } from "./app";

const t = strings.forms;

const firstPage = (page: Page) => page.getByRole("img", { name: strings.canvas.page(1) });
const unsaved = (page: Page, name: string) =>
  page.getByRole("tab", { name: new RegExp(`^${name}\\s*${strings.tabs.unsaved}$`) });

/** The field boxes on the pages, by what they are called. */
const box = (page: Page, label: string) => page.locator(`[data-page-fields] [aria-label="${label}"]`);

test("every kind of field is filled in, and the saved copy has the values (B2-09)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-forms-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await expect(box(page, "Your name")).toHaveValue("Jane Q. Public");
    await expect(box(page, "locked")).toHaveAttribute("readonly", "");
    await expect(box(page, "Code of at most five characters")).toHaveAttribute("maxlength", "5");

    await box(page, "Your name").fill("林 小明");
    await box(page, "Your name").press("Enter");
    await expect(unsaved(page, "form\\.pdf")).toBeVisible();
    await box(page, "Notes").fill("one\ntwo");
    await box(page, "Code of at most five characters").fill("AB12Z");
    await box(page, "I agree").check();
    await page.getByRole("radio", { name: t.choice("Size", "Medium") }).check();
    await box(page, "Country").selectOption("JP");
    await box(page, "Fruit").selectOption("cherry");
    // The last text box is only sent once it is left.
    await box(page, "Required").fill("done");
    await box(page, "Required").press("Enter");
    await expect(box(page, "Required")).toHaveValue("done");

    const copy = path.join(folder, "filled.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(box(reopened, "Your name")).toHaveValue("林 小明");
    await expect(box(reopened, "Notes")).toHaveValue("one\ntwo");
    await expect(box(reopened, "Code of at most five characters")).toHaveValue("AB12Z");
    await expect(box(reopened, "I agree")).toBeChecked();
    await expect(reopened.getByRole("radio", { name: t.choice("Size", "Medium") })).toBeChecked();
    await expect(reopened.getByRole("radio", { name: t.choice("Size", "Large") })).not.toBeChecked();
    await expect(box(reopened, "Country")).toHaveValue("JP");
    await expect(box(reopened, "Fruit")).toHaveValue("cherry");
    await expect(box(reopened, "Required")).toHaveValue("done");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("closing the window while a value is being typed asks whether to save it (#153)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-forms-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    // Typed, and the box not left: the window's close button must not lose the value.
    await box(page, "Your name").fill("林 小明");
    await closeAppWindow(page);
    const question = page.getByRole("dialog", { name: strings.saving.askTitle });
    await expect(question).toContainText(strings.saving.askOne("form.pdf"));
    await question.getByRole("button", { name: strings.saving.cancel }).click();
    await expect(question).toHaveCount(0);
    await expect(unsaved(page, "form\\.pdf")).toBeVisible();
    expect(appRunning(page)).toBe(true);

    await closeAppWindow(page);
    await question.getByRole("button", { name: strings.saving.save, exact: true }).click();
    await expect.poll(() => appRunning(page), { timeout: 15_000 }).toBe(false);

    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(box(reopened, "Your name")).toHaveValue("林 小明");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("a field with scripts can be filled in, and says that its scripts do not run (B2-09)", async ({ launch }) => {
  const page = await launch(corpus("malicious/field-aa.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const amount = box(page, "amount");
  await amount.click();
  await expect(page.getByRole("contentinfo")).toContainText(t.scriptNotRun);
  await amount.fill("12.5");
  await amount.press("Enter");
  await expect(unsaved(page, "field-aa\\.pdf")).toBeVisible();
  // Its scripts would have shown an alert; nothing ran.
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(amount).toHaveValue("12.5");
});

/** Builds a minimal 1-page PDF with a password text field (`/Ff` bit 14 = 8192) and a regular text field. */
function buildPasswordFormPdf(): Buffer {
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R] >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 8192 /T (secret) /TU (Password) /Rect [72 650 300 674] /F 4 /P 3 0 R >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (plain) /TU (Plain text) /Rect [72 600 300 624] /F 4 /P 3 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  ];
  const chunks: Buffer[] = [Buffer.from("%PDF-1.4\n", "latin1")];
  let offset = chunks[0]!.length;
  const offsets: number[] = [];
  for (let i = 0; i < objects.length; i++) {
    offsets.push(offset);
    const chunk = Buffer.from(`${i + 1} 0 obj\n${objects[i]}\nendobj\n`, "latin1");
    chunks.push(chunk);
    offset += chunk.length;
  }
  const xrefOffset = offset;
  const xrefLines = [`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`];
  for (const objOffset of offsets) {
    xrefLines.push(`${String(objOffset).padStart(10, "0")} 00000 n \n`);
  }
  xrefLines.push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xrefOffset}\n%%EOF\n`);
  chunks.push(Buffer.from(xrefLines.join(""), "latin1"));
  return Buffer.concat(chunks);
}

test("a password field's value is not written into the saved file (#864)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-password-field-"));
  try {
    const file = path.join(folder, "password-form.pdf");
    writeFileSync(file, buildPasswordFormPdf());
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const secret = box(page, "Password");
    const plain = box(page, "Plain text");
    await expect(secret).toHaveAttribute("type", "password");
    await expect(secret).toHaveAttribute("title", t.passwordNotSaved);

    await secret.click();
    await expect(page.getByRole("contentinfo")).toContainText(t.passwordNotSaved);
    await secret.fill("Pass123");
    await secret.press("Enter");
    await expect(secret).toHaveValue("Pass123");
    await expect(unsaved(page, "password-form\\.pdf")).toHaveCount(0);

    // Fill a regular field so saving writes a new copy.
    await plain.fill("Public Note");
    await plain.press("Enter");
    await expect(unsaved(page, "password-form\\.pdf")).toBeVisible();

    const copy = path.join(folder, "saved.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: copy });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    expect(readFileSync(copy).includes(Buffer.from("Pass123"))).toBe(false);
    await quit(page);

    const reopened = await launch(copy);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(box(reopened, "Plain text")).toHaveValue("Public Note");
    await expect(box(reopened, "Password")).toHaveValue("");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("flattening turns the fields into page content, saved as another file (B2-09)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-flatten-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await box(page, "Your name").fill("Flattened Name");
    await box(page, "Your name").press("Enter");
    await expect(unsaved(page, "form\\.pdf")).toBeVisible();

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) }).click();
    const dialog = page.getByRole("dialog", { name: t.flattenDialog.title });
    await dialog.getByRole("button", { name: t.flattenDialog.confirm }).click();
    // Where to save the flattened document is asked next; the fields are gone from the page.
    const flattened = path.join(folder, "flattened.pdf");
    await answerFileDialog(page, { path: flattened });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await expect(page.locator("[data-page-fields]")).toHaveCount(0);
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await expect(page.getByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) })).toHaveCount(0);
    await page.keyboard.press("Escape");
    await quit(page);

    // The saved file has no form, and the value is on its page, where search finds it.
    const reopened = await launch(flattened);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(reopened.locator("[data-page-fields]")).toHaveCount(0);
    await reopened.keyboard.press("Control+f");
    const input = reopened.getByRole("textbox", { name: strings.search.placeholder });
    await input.fill("Flattened Name");
    await input.press("Enter");
    await expect(reopened.locator("[data-highlights] polygon")).not.toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("fills two fields and exports form data as XFDF without private data (B9-05)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-export-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    await box(page, "Your name").fill("林 小明");
    await box(page, "Your name").press("Enter");
    await expect(unsaved(page, "form\\.pdf")).toBeVisible();
    await box(page, "Country").selectOption("JP");
    await expect(box(page, "Country")).toHaveValue("JP");

    const xfdfFile = path.join(folder, "exported.xfdf");
    const dialogReport = answerFileDialog(page, { path: xfdfFile });

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(t.exportData.replace("…", "")) }).click();

    await dialogReport;
    await expect(page.getByRole("contentinfo")).toContainText(t.exportDone(9));
    expect(existsSync(xfdfFile)).toBe(true);

    const xml = readFileSync(xfdfFile, "utf8");
    const parsed = await page.evaluate((content) => {
      const parser = new DOMParser();
      const doc = parser.parseFromString(content, "application/xml");
      const errorNode = doc.querySelector("parsererror");
      if (errorNode) return { error: errorNode.textContent };
      const root = doc.documentElement;
      const f = root.querySelector("f");
      const values: Record<string, string> = {};
      for (const field of Array.from(root.querySelectorAll("fields > field"))) {
        const name = field.getAttribute("name");
        const val = field.querySelector(":scope > value")?.textContent ?? "";
        if (name) values[name] = val;
      }
      return {
        rootTag: root.tagName,
        xmlns: root.getAttribute("xmlns"),
        href: f?.getAttribute("href"),
        values,
      };
    }, xml);

    expect(parsed.error).toBeUndefined();
    expect(parsed.rootTag).toBe("xfdf");
    expect(parsed.xmlns).toBe("http://ns.adobe.com/xfdf/");
    expect(parsed.href).toBe("form.pdf");
    expect(parsed.values?.name).toBe("林 小明");
    expect(parsed.values?.country).toBe("JP");
    expect(xml).not.toContain("<ids");
    expect(xml).not.toContain(folder);
    expect(readdirSync(folder).sort()).toEqual(["exported.xfdf", "form.pdf"]);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});
