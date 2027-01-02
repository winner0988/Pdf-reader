// Filling in a form (B2-09) in the real app: every kind of field of a sample form is filled in and
// the document saved as a copy; the copy opens again with the values. A form's
// scripts run only while the user has them on. Flattening turns the fields into page content, which is saved as another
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

test("saving during rapid radio changes keeps the last choice after reopening (#960)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-radio-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const small = page.getByRole("radio", { name: t.choice("Size", "Small") });
    const medium = page.getByRole("radio", { name: t.choice("Size", "Medium") });

    // Hold the first edit until all three clicks and Ctrl+S. Forward every call to the real app.
    const edits = await page.evaluateHandle(() => {
      const send = window.fetch.bind(window);
      let count = 0;
      let release!: () => void;
      const held = new Promise<void>((resolve) => { release = resolve; });
      window.fetch = async (input, init) => {
        const url = input instanceof Request ? input.url : String(input);
        if (url === "http://ipc.localhost/apply_edit" && ++count === 1) await held;
        return send(input, init);
      };
      return { count: () => count, release };
    });
    try {
      await small.click();
      await expect.poll(() => edits.evaluate((e) => e.count())).toBe(1);
      await medium.click();
      await small.click();
      await page.keyboard.press("Control+S");
    } finally {
      await edits.evaluate((e) => e.release());
    }
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    const count = await edits.evaluate((e) => e.count());
    await quit(page);

    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    const selected = reopened.getByRole("radio", { checked: true });
    await expect(selected).toHaveCount(1);
    // Checking the value alone would also pass if only the first click were saved.
    expect({ count, choice: await selected.getAttribute("aria-label") }).toEqual({
      count: 3,
      choice: t.choice("Size", "Small"),
    });
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("undoing what was filled in shows what the document has again (#990)", async ({ launch }) => {
  // Nothing is saved: the corpus file itself is never written.
  const page = await launch(corpus("benign/form-fields.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const agree = box(page, "I agree");
  const country = box(page, "Country");
  /** Changes the document, and waits until the page shows the new one. */
  const change = async (act: () => Promise<unknown>) => {
    const before = await firstPage(page).getAttribute("data-doc");
    await act();
    await expect(firstPage(page)).not.toHaveAttribute("data-doc", before ?? "");
  };
  const undo = () => change(() => page.keyboard.press("Control+z"));
  await change(() => country.selectOption("JP"));
  await change(() => agree.check());
  await expect(unsaved(page, "form-fields\\.pdf")).toBeVisible();
  await undo();
  await expect(agree).not.toBeChecked();
  await expect(country).toHaveValue("JP");
  await undo();
  await expect(country).toHaveValue("TW");
  await expect(agree).not.toBeChecked();
  await expect(page.getByRole("tab", { name: "form-fields.pdf", exact: true })).toBeVisible();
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

test("a form's scripts run only once the user turns them on, and show no window (B2-09, #908)", async ({ launch }) => {
  const page = await launch(corpus("malicious/field-aa.pdf"));
  const windows: string[] = [];
  page.on("dialog", (dialog) => {
    windows.push(dialog.message());
    void dialog.dismiss();
  });
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const amount = box(page, "amount");
  const bar = page.getByRole("region", { name: t.scripts.barLabel });
  await amount.click();
  // Going into the field offers nothing; changing it does, and typing goes on.
  await expect(page.getByRole("button", { name: t.scripts.entryTurnOn })).toBeVisible();
  await expect(bar).toHaveCount(0);
  await amount.fill("12.5");
  await expect(bar).toContainText(t.scripts.offer.formats);
  await expect(amount).toBeFocused();
  await bar.getByRole("button", { name: t.scripts.keepOff }).click();
  await expect(bar).toHaveCount(0);
  await expect(unsaved(page, "field-aa\\.pdf")).toBeVisible();
  await expect(amount).toHaveValue("12.5");
  await expect(page.getByText(strings.banner.formActions.alert)).toHaveCount(0);

  await page.getByRole("button", { name: t.scripts.entryTurnOn }).click();
  await expect(page.getByTestId("form-scripts-entry")).toContainText(t.scripts.entry.on);
  await amount.fill("13");
  await amount.press("Enter");
  // The script asked for an alert: nothing opened, and the banner says so.
  await expect(page.getByRole("region", { name: strings.banner.label })).toContainText(strings.banner.formActions.alert);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  expect(windows).toEqual([]);
});

test("turned on from the bar, the scripts calculate and format as the user fills in (#908)", async ({ launch }) => {
  const page = await launch(corpus("benign/form-calculation.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const first = box(page, "First number");
  const before = await first.boundingBox();
  await first.fill("1");
  await expect(page.getByRole("region", { name: t.scripts.barLabel })).toBeVisible();
  // The page has not moved under the pointer.
  await expect
    .poll(async () => Math.abs((await first.boundingBox())!.y - before!.y))
    .toBeLessThanOrEqual(1);
  await page
    .getByRole("region", { name: t.scripts.barLabel })
    .getByRole("button", { name: t.scripts.turnOn, exact: true })
    .click();
  // The user goes on typing at once, in the box that has the focus again.
  await expect(first).toBeFocused();
  await page.keyboard.press("End");
  await page.keyboard.type("5");
  await expect(page.getByTestId("form-scripts-entry")).toContainText(t.scripts.entry.on);
  await expect(first).toHaveValue("15");
  await box(page, "Second number").fill("25");
  await box(page, "Second number").press("Enter");
  await expect(box(page, "Total")).toHaveValue("40.00");
});

test("a total is calculated after all when the user first kept the scripts off (#908, ADR 0045)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-scripts-"));
  try {
    const file = path.join(folder, "order.pdf");
    writeFileSync(file, buildCalculatedFormPdf());
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const bar = page.getByRole("region", { name: t.scripts.barLabel });
    const total = box(page, "Total");

    // The name has nothing to do with the total, and yet its first change is when they are offered.
    await box(page, "Name").pressSequentially("Jane");
    await expect(bar).toContainText(t.scripts.offer.calculates);
    await expect(box(page, "Name")).toHaveValue("Jane");
    await bar.getByRole("button", { name: t.scripts.keepOff }).click();
    await box(page, "First").fill("15");
    await box(page, "Second").fill("25");
    await box(page, "Second").press("Enter");
    await expect(unsaved(page, "order\\.pdf")).toBeVisible();
    await expect(box(page, "Second")).toHaveValue("25");
    await expect(bar).toHaveCount(0);
    await expect(total).toHaveValue("");

    await page.getByRole("button", { name: t.scripts.entryTurnOn }).click();
    await expect(total).toHaveValue("40");
    await box(page, "Second").fill("5");
    await box(page, "Second").press("Enter");
    await expect(total).toHaveValue("20");

    // Off again: what was calculated stays.
    await page.getByRole("button", { name: t.scripts.entryTurnOff }).click();
    await box(page, "Second").fill("1");
    await box(page, "Second").press("Enter");
    await expect(page.getByRole("button", { name: t.scripts.entryTurnOn })).toBeVisible();
    await expect(box(page, "Second")).toHaveValue("1");
    await expect(total).toHaveValue("20");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

/** A name, two numbers without scripts, and their sum, which is the only field in `/CO`. */
function buildCalculatedFormPdf(): Buffer {
  const field = (name: string, bottom: number, more = "") =>
    `<< /Type /Annot /Subtype /Widget /FT /Tx /T (${name}) /TU (${name}) /Rect [72 ${bottom} 300 ${bottom + 24}] /F 4 /P 3 0 R ${more}>>`;
  const sum = 'AFSimple_Calculate("SUM", new Array("First", "Second"));';
  return buildPdf([
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R 6 0 R 7 0 R] /CO [7 0 R] /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 8 0 R >> >> >> >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R 6 0 R 7 0 R] >>",
    field("Name", 650),
    field("First", 600),
    field("Second", 550),
    field("Total", 500, `/Ff 1 /AA << /C << /S /JavaScript /JS (${sum}) >> >> `),
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  ]);
}

/** Builds a PDF of these objects, numbered from 1; the first one is its catalog. */
function buildPdf(objects: string[]): Buffer {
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

/** Builds a minimal 1-page PDF with a password text field (`/Ff` bit 14 = 8192) and a regular text field. */
function buildPasswordFormPdf(): Buffer {
  return buildPdf([
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 5 0 R] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 6 0 R >> >> >> >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R 5 0 R] >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /Ff 8192 /T (secret) /TU (Password) /Rect [72 650 300 674] /F 4 /P 3 0 R >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (plain) /TU (Plain text) /Rect [72 600 300 624] /F 4 /P 3 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
  ]);
}

/** Builds a PDF of 10 pages with a text field on the first one, which can be scrolled far away. */
function buildLongFormPdf(): Buffer {
  const blank = Array.from({ length: 9 }, (_, i) => i + 6);
  return buildPdf([
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R] /NeedAppearances true /DA (/Helv 11 Tf 0 g) /DR << /Font << /Helv 5 0 R >> >> >> >>",
    `<< /Type /Pages /Kids [3 0 R ${blank.map((id) => `${id} 0 R`).join(" ")}] /Count 10 >>`,
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R] >>",
    "<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /TU (Your name) /Rect [72 650 300 674] /F 4 /P 3 0 R >>",
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    ...blank.map(() => "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>"),
  ]);
}

test("what is being typed is kept when its page is scrolled away, and saved (#996)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-scroll-field-"));
  try {
    const file = path.join(folder, "long.pdf");
    writeFileSync(file, buildLongFormPdf());
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const name = box(page, "Your name");
    const scrollTo = (end: "top" | "bottom") =>
      page.locator('[data-region="canvas"]').evaluate((el, to) => {
        el.scrollTop = to === "top" ? 0 : el.scrollHeight;
      }, end);

    // Typed, and the box not left: its page is removed while the user is still in it.
    await name.fill("林 小明");
    await expect(name).toBeFocused();
    await scrollTo("bottom");
    await expect(name).toHaveCount(0);
    await expect(unsaved(page, "long\\.pdf")).toBeVisible();
    await page.keyboard.press("Control+S");
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await scrollTo("top");
    await expect(name).toHaveValue("林 小明");
    await quit(page);

    const reopened = await launch(file);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await expect(box(reopened, "Your name")).toHaveValue("林 小明");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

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

test("fills a cleared form in again from the XFDF it was exported to, undone in one step (B9-05)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-import-"));
  try {
    const file = path.join(folder, "form.pdf");
    copyFileSync(corpus("benign/form-fields.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    const choose = async (label: string) => {
      await page.getByRole("button", { name: strings.toolbar.more }).click();
      await page.getByRole("menuitem", { name: new RegExp(label.replace("…", "")) }).click();
    };

    await box(page, "Your name").fill("林 小明");
    await box(page, "Your name").press("Enter");
    await expect(unsaved(page, "form\\.pdf")).toBeVisible();
    await box(page, "Country").selectOption("JP");
    await expect(box(page, "Country")).toHaveValue("JP");

    const xfdfFile = path.join(folder, "exported.xfdf");
    const saveReport = answerFileDialog(page, { path: xfdfFile });
    await choose(t.exportData);
    await saveReport;
    await expect(page.getByRole("contentinfo")).toContainText(t.exportDone(9));

    await choose(t.reset);
    await page.getByRole("dialog").getByRole("button", { name: t.resetDialog.confirm }).click();
    await expect(box(page, "Your name")).not.toHaveValue("林 小明");
    await expect(box(page, "Country")).not.toHaveValue("JP");

    const text = strings.importFormData;
    const openReport = answerFileDialog(page, { path: xfdfFile });
    await choose(text.menu);
    await openReport;
    const dialog = page.getByRole("dialog", { name: text.title });
    // All nine but the read-only one.
    await expect(dialog).toContainText(text.readyCount(8));
    await expect(dialog).toContainText(text.skipReasons.readOnly(1));
    // The file names this PDF: there is nothing to ask.
    await expect(dialog.getByRole("note")).toHaveCount(0);
    await dialog.getByRole("button", { name: text.confirm }).click();
    await expect(page.getByRole("contentinfo")).toContainText(text.done(8));
    await expect(box(page, "Your name")).toHaveValue("林 小明");
    await expect(box(page, "Country")).toHaveValue("JP");

    await page.keyboard.press("Control+z");
    await expect(box(page, "Your name")).not.toHaveValue("林 小明");
    await expect(box(page, "Country")).not.toHaveValue("JP");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("refuses a form data file with a stream and keeps the form usable (B9-05)", async ({ launch }) => {
  const page = await launch(corpus("benign/form-fields.pdf"));
  await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
  const text = strings.importFormData;
  const openReport = answerFileDialog(page, { path: corpus("form-data/stream.fdf") });
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: new RegExp(text.menu.replace("…", "")) }).click();
  await openReport;
  const dialog = page.getByRole("dialog", { name: text.refusedTitle });
  await expect(dialog.getByRole("alert")).toHaveText(text.refusal.streamForbidden);
  await dialog.getByRole("button", { name: text.close }).first().click();
  await expect(dialog).toHaveCount(0);

  await box(page, "Your name").fill("Still works");
  await box(page, "Your name").press("Enter");
  await expect(unsaved(page, "form-fields\\.pdf")).toBeVisible();
});

test("create every form field kind, edit properties, save, reopen, fill, and flatten (#687)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-edit-"));
  try {
    const file = path.join(folder, "blank.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const em = strings.forms.editMode;
    // Enter Form Edit Mode via "⋯" menu
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(em.menu) }).click();
    const band = page.getByRole("region", { name: em.modeLabel });
    await expect(band).toBeVisible();
    const panel = page.getByRole("complementary", { name: em.panelLabel });
    await expect(panel).toBeVisible();

    const dragPlace = async (kind: keyof typeof em.kinds, yOffset: number, width: number, height: number) => {
      await band.getByRole("button", { name: em.kinds[kind] }).click();
      const overlay = page.locator("[data-form-place-page='1']");
      await expect(overlay).toBeVisible();
      const bounds = await overlay.boundingBox();
      expect(bounds).not.toBeNull();
      const x = bounds!.x + 60;
      const y = bounds!.y + yOffset;
      await page.mouse.move(x, y);
      await page.mouse.down();
      await page.mouse.move(x + width, y + height, { steps: 4 });
      await page.mouse.up();
    };

    const nameInput = panel.getByLabel(em.fields.name, { exact: true });
    const tooltipInput = panel.getByLabel(em.fields.tooltip, { exact: true });
    const exportValueInput = panel.getByLabel(em.fields.exportValue, { exact: true });
    const optionLabelInput = panel.getByLabel(em.fields.optionLabel, { exact: true });
    const optionValueInput = panel.getByLabel(em.fields.optionValue, { exact: true });
    const applyBtn = panel.getByRole("button", { name: em.applyProperties, exact: true });
    const addOptionBtn = panel.getByRole("button", { name: em.fields.addOption, exact: true });

    const commitProperties = async () => {
      await expect(applyBtn).toBeEnabled();
      await applyBtn.click();
      await expect(applyBtn).toBeDisabled();
      await expect(tooltipInput).toBeEnabled();
    };

    // 1. Text field: create and edit name + tooltip
    await dragPlace("text", 40, 180, 28);
    await expect(nameInput).toHaveValue("Text1");
    await nameInput.fill("Applicant");
    await tooltipInput.fill("申請人姓名");
    await commitProperties();
    await expect(
      page.getByRole("button", { name: em.fieldOutlineLabel("Applicant", em.kinds.text, false) }),
    ).toBeVisible();

    // 2. Checkbox: create and set tooltip
    await dragPlace("checkbox", 90, 24, 24);
    await expect(nameInput).toHaveValue("Check1");
    await tooltipInput.fill("確認同意");
    await commitProperties();
    await expect(tooltipInput).toHaveValue("確認同意");

    // 3. Radio button: create, set tooltip, and add a second button to the group
    await dragPlace("radio", 135, 24, 24);
    await expect(nameInput).toHaveValue("Radio1");
    await tooltipInput.fill("方案");
    await commitProperties();
    await expect(tooltipInput).toHaveValue("方案");
    await panel.getByRole("button", { name: em.fields.addRadioToGroup, exact: true }).click();
    await expect(exportValueInput).toHaveValue("Choice2");

    // 4. Combo box: create and add options
    await dragPlace("combo", 210, 160, 28);
    await expect(nameInput).toHaveValue("Choice1");
    await tooltipInput.fill("城市");
    await optionLabelInput.fill("臺北");
    await optionValueInput.fill("TPE");
    await addOptionBtn.click();
    await optionLabelInput.fill("高雄");
    await optionValueInput.fill("KHH");
    await addOptionBtn.click();
    await commitProperties();
    await expect(tooltipInput).toHaveValue("城市");

    // 5. List box: create and add options
    await dragPlace("list", 260, 160, 72);
    await expect(nameInput).toHaveValue("List1");
    await tooltipInput.fill("顏色");
    await optionLabelInput.fill("紅");
    await optionValueInput.fill("red");
    await addOptionBtn.click();
    await optionLabelInput.fill("藍");
    await optionValueInput.fill("blue");
    await addOptionBtn.click();
    await commitProperties();
    await expect(tooltipInput).toHaveValue("顏色");

    // 6. Signature field: create and set tooltip
    await dragPlace("signature", 350, 180, 48);
    await expect(nameInput).toHaveValue("Signature1");
    await tooltipInput.fill("簽名欄");
    await commitProperties();
    await expect(tooltipInput).toHaveValue("簽名欄");

    // Exit Form Edit Mode
    await band.getByRole("button", { name: em.exitMode, exact: true }).click();
    await expect(band).toHaveCount(0);

    // Save As, quit, reopen, and fill in the created fields
    const saved = path.join(folder, "created-form.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: saved });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const reopened = await launch(saved);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await box(reopened, "申請人姓名").fill("Applicant Chen");
    await box(reopened, "申請人姓名").press("Enter");
    await box(reopened, "確認同意").check();
    await reopened.getByRole("radio", { name: t.choice("方案", "Choice2") }).check();
    await box(reopened, "城市").selectOption("KHH");
    await box(reopened, "顏色").selectOption("blue");

    // Flatten and save, then verify filled value appears in page text
    await reopened.getByRole("button", { name: strings.toolbar.more }).click();
    await reopened.getByRole("menuitem", { name: new RegExp(t.flatten.replace("…", "")) }).click();
    const dialog = reopened.getByRole("dialog", { name: t.flattenDialog.title });
    await dialog.getByRole("button", { name: t.flattenDialog.confirm }).click();
    const flattened = path.join(folder, "created-flattened.pdf");
    await answerFileDialog(reopened, { path: flattened });
    await expect(reopened.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(reopened);

    const flatPage = await launch(flattened);
    await expect(firstPage(flatPage)).toHaveAttribute("data-state", "ready");
    await expect(flatPage.locator("[data-page-fields]")).toHaveCount(0);
    await flatPage.keyboard.press("Control+f");
    const searchInput = flatPage.getByRole("textbox", { name: strings.search.placeholder });
    await searchInput.fill("Applicant Chen");
    await searchInput.press("Enter");
    await expect(flatPage.locator("[data-highlights] polygon")).not.toHaveCount(0);
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("keyboard-only creation of a form field in visible center (#687)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-kb-"));
  try {
    const file = path.join(folder, "blank.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const em = strings.forms.editMode;
    // Open Command Palette via Ctrl+K and start Form Edit Mode with keyboard
    await page.keyboard.press("Control+k");
    const paletteInput = page.getByRole("combobox");
    await paletteInput.fill(em.menu);
    await page.keyboard.press("Enter");

    const band = page.getByRole("region", { name: em.modeLabel });
    await expect(band).toBeVisible();

    // Select Text kind and place at center via keyboard Enter
    const textBtn = band.getByRole("button", { name: em.kinds.text });
    await textBtn.focus();
    await page.keyboard.press("Enter");
    const centerBtn = band.getByRole("button", { name: em.placeAtCenter });
    await centerBtn.focus();
    await page.keyboard.press("Enter");

    const fieldBtn = page.getByRole("button", {
      name: em.fieldOutlineLabel("Text1", em.kinds.text, false),
    });
    await expect(fieldBtn).toBeVisible();
    await expect(fieldBtn).toHaveAttribute("aria-pressed", "true");

    // Exit via Esc twice (first deselects, second leaves Form Edit Mode)
    await page.keyboard.press("Escape");
    await expect(fieldBtn).toHaveAttribute("aria-pressed", "false");
    await page.keyboard.press("Escape");
    await expect(band).toHaveCount(0);

    // The keyboard-created field is immediately fillable on the page
    await expect(box(page, "Text1")).toBeVisible();
    await box(page, "Text1").fill("KeyboardOK");
    await box(page, "Text1").press("Enter");
    await expect(box(page, "Text1")).toHaveValue("KeyboardOK");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});

test("detects the fields of a printed form, adds the wanted ones, undoes, saves and fills (#929)", async ({ launch }) => {
  const folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-form-detect-"));
  try {
    const file = path.join(folder, "printed.pdf");
    copyFileSync(corpus("benign/form-detection.pdf"), file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const em = strings.forms.editMode;
    const d = em.detect;
    const fields = page.locator("[data-page-editable-fields='1'] [data-editable-field]");
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(em.menu) }).click();
    const band = page.getByRole("region", { name: em.modeLabel });
    await band.getByRole("button", { name: d.button, exact: true }).click();

    // Nothing is written before the suggestions are accepted.
    const panel = page.getByRole("complementary", { name: d.title(1, 13) });
    await expect(panel).toBeVisible();
    await expect(page.locator("[data-detected-field]")).toHaveCount(13);
    await expect(fields).toHaveCount(0);
    await expect(unsaved(page, "printed\\.pdf")).toHaveCount(0);
    await panel.getByRole("button", { name: d.cancel, exact: true }).click();
    await expect(page.locator("[data-detected-field]")).toHaveCount(0);

    // One is left out in the list, one on the page.
    await band.getByRole("button", { name: d.button, exact: true }).click();
    await panel.getByRole("checkbox", { name: d.fieldLabel("Phone", em.kinds.text), exact: true }).uncheck();
    await page.locator("[data-detected-field='Address']").click();
    await panel.getByRole("button", { name: d.accept(11), exact: true }).click();
    await expect(fields).toHaveCount(11);

    // One step back takes all of them, one forward brings them again.
    await page.keyboard.press("Control+z");
    await expect(fields).toHaveCount(0);
    await page.keyboard.press("Control+y");
    await expect(fields).toHaveCount(11);

    // What has a field is not suggested again.
    await band.getByRole("button", { name: d.button, exact: true }).click();
    await expect(page.getByRole("complementary", { name: d.title(1, 2) })).toBeVisible();
    await page.keyboard.press("Escape");
    await band.getByRole("button", { name: em.exitMode, exact: true }).click();

    const saved = path.join(folder, "with-fields.pdf");
    await page.keyboard.press("Control+Shift+S");
    await answerFileDialog(page, { path: saved });
    await expect(page.getByRole("contentinfo")).toContainText(strings.saving.saved);
    await quit(page);

    const reopened = await launch(saved);
    await expect(firstPage(reopened)).toHaveAttribute("data-state", "ready");
    await box(reopened, "姓名：").fill("陳小明");
    await box(reopened, "姓名：").press("Enter");
    await box(reopened, "Yes").check();
    await expect(box(reopened, "姓名：")).toHaveValue("陳小明");
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  }
});
