// Signing a document (B3-06, ADR 0020) in the real app: the certificate file is chosen in the
// system's open dialog and the signed copy's place in its save dialog (both answered through UI
// Automation), or the certificate is one of this computer's store; the main process signs with the
// corpus's test certificate, a new worker verifies the copy, and the copy opens in a tab of its own
// with its signature valid. The document's own file is not touched, and the password shows nowhere.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, test } from "./app";

type TauriWindow = {
  __TAURI_INTERNALS__: { invoke(command: string, args?: Record<string, unknown>): Promise<unknown> };
};

const t = strings.signing;
const PASSWORD = "corpus-test-password";
const SIGNER = "PDF Reader test corpus signer (NOT TRUSTED)";

/**
 * Importing a certificate file adds it to Windows' own key machinery for the current user: only on
 * a runner that is thrown away after the run (CI), or when asked for with `E2E_SIGNING=1`.
 */
const MAY_IMPORT = !!process.env.CI || process.env.E2E_SIGNING === "1";
const WHY_NOT = "it imports a test certificate: only on a runner that is thrown away (E2E_SIGNING=1 asks for it)";

const firstPage = (page: Page) => page.getByRole("img", { name: strings.canvas.page(1) }).first();
const sha256 = (file: string) => createHash("sha256").update(readFileSync(file)).digest("hex");

async function openDialog(page: Page) {
  await page.getByRole("button", { name: strings.toolbar.more }).click();
  await page.getByRole("menuitem", { name: new RegExp(strings.menu.sign.replace("…", "")) }).click();
  return page.getByRole("dialog", { name: t.title });
}

async function chooseCertificate(page: Page, name: string) {
  const dialog = page.getByRole("dialog", { name: t.title });
  // This computer may have certificates of its own, which would come first.
  await dialog.getByRole("radio", { name: t.sourceFile }).check();
  await dialog.getByRole("button", { name: t.chooseFile }).click();
  await answerFileDialog(page, { path: corpus(`certificates/${name}`) });
  await expect(dialog).toContainText(name);
}

/** Runs a Windows PowerShell `script` and gives what it wrote. */
function powerShell(script: string): string {
  return execFileSync("powershell.exe", ["-NoProfile", "-NonInteractive", "-Command", script], {
    encoding: "utf8",
    // PowerShell 7 runs the tests on CI, and the module path it hands down finds its own modules
    // first, which Windows PowerShell cannot load (`ConvertTo-SecureString`, the `Cert:` drive).
    // With no module path, Windows PowerShell finds its own.
    env: Object.fromEntries(Object.entries(process.env).filter(([name]) => name.toLowerCase() !== "psmodulepath")),
  }).trim();
}

/**
 * Puts the corpus's signing certificate in the user's Personal store with its key kept by Windows,
 * as an import or a smart card's driver leaves one; gives its thumbprint, to take it out again.
 */
function putInStore(): string {
  return powerShell(
    [
      "$ErrorActionPreference = 'Stop'",
      `$password = ConvertTo-SecureString -String '${PASSWORD}' -AsPlainText -Force`,
      `(Import-PfxCertificate -FilePath '${corpus("certificates/signer.pfx")}' -CertStoreLocation Cert:\\CurrentUser\\My -Password $password).Thumbprint`,
    ].join("; "),
  );
}

/** Takes the certificate `thumbprint` out of the user's Personal store, key and all. */
function takeOutOfStore(thumbprint: string) {
  if (/^[0-9A-F]{40}$/.test(thumbprint)) {
    powerShell(`Remove-Item -Path 'Cert:\\CurrentUser\\My\\${thumbprint}' -DeleteKey`);
  }
}

test.describe("signing a document", () => {
  let folder: string;
  test.beforeEach(() => {
    folder = mkdtempSync(path.join(tmpdir(), "pdf-reader-e2e-signing-"));
  });
  test.afterEach(() => {
    rmSync(folder, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  });

  test("the signed copy opens with its signature valid, and the document's file is untouched", async ({ launch }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const file = path.join(folder, "contract.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const before = sha256(file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    const start = dialog.getByRole("button", { name: t.start });
    await expect(start).toBeDisabled();
    await chooseCertificate(page, "signer.pfx");
    await dialog.getByLabel(t.passwordLabel, { exact: true }).fill(PASSWORD);
    await dialog.getByLabel(t.reasonLabel, { exact: true }).fill("同意本合約");
    await start.click();

    const copy = path.join(folder, "contract（已簽署）.pdf");
    await answerFileDialog(page, { path: copy });
    // Signed, the dialog says so in its title: it is found by that one.
    const done = page.getByRole("dialog", { name: t.resultTitle });
    await expect(done.getByRole("status")).toContainText(t.result("contract（已簽署）.pdf"));
    await done.getByRole("button", { name: t.done }).click();

    // The copy opened in a tab of its own, and its signature holds; nobody vouches for a test signer.
    await expect(page.getByRole("tab", { name: /contract（已簽署）\.pdf/ })).toHaveAttribute("aria-selected", "true");
    const banner = page.getByRole("region", { name: strings.signatures.label });
    await expect(banner).toHaveAttribute("data-signatures", "unconfirmed");
    await banner.getByRole("button", { name: strings.signatures.details }).click();
    const panel = page.getByRole("complementary", { name: strings.signatures.detailsTitle });
    await expect(panel).toContainText(strings.signatures.status.unconfirmed);
    await expect(panel).toContainText(SIGNER);

    // The document's file is as it was; the copy is that file with the signature appended, and has
    // no password in it.
    expect(sha256(file)).toBe(before);
    const signed = readFileSync(copy);
    expect(signed.subarray(0, original.length).equals(original)).toBe(true);
    expect(signed.includes(PASSWORD)).toBe(false);
    expect(await page.content()).not.toContain(PASSWORD);
  });

  test("signs into an existing empty signature field and opens a valid signed copy (#902)", async ({ launch }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const file = path.join(folder, "application.pdf");
    copyFileSync(corpus("benign/signature-field-unsigned.pdf"), file);
    const before = sha256(file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    await expect(dialog.getByText(t.whereTitle)).toBeVisible();
    await expect(dialog.getByRole("radio", { name: t.fieldLabel("ApplicantSig", 1) })).toBeChecked();

    await chooseCertificate(page, "signer.pfx");
    await dialog.getByLabel(t.passwordLabel, { exact: true }).fill(PASSWORD);
    await dialog.getByRole("button", { name: t.start }).click();

    const copy = path.join(folder, "application（已簽署）.pdf");
    await answerFileDialog(page, { path: copy });
    const done = page.getByRole("dialog", { name: t.resultTitle });
    await expect(done.getByRole("status")).toContainText(t.result("application（已簽署）.pdf"));
    await done.getByRole("button", { name: t.done }).click();

    await expect(page.getByRole("tab", { name: /application（已簽署）\.pdf/ })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    const banner = page.getByRole("region", { name: strings.signatures.label });
    await expect(banner).toHaveAttribute("data-signatures", "unconfirmed");
    await banner.getByRole("button", { name: strings.signatures.details }).click();
    const panel = page.getByRole("complementary", { name: strings.signatures.detailsTitle });
    await expect(panel).toContainText(strings.signatures.status.unconfirmed);
    await expect(panel).toContainText("ApplicantSig");
    await expect(panel).toContainText(SIGNER);

    expect(sha256(file)).toBe(before);
    const signed = readFileSync(copy);
    expect(signed.subarray(0, original.length).equals(original)).toBe(true);
    expect(signed.includes("Signature1")).toBe(false);
    expect(signed.includes(PASSWORD)).toBe(false);
  });

  test("a certificate of this computer signs with no password: its key stays where Windows keeps it", async ({
    launch,
  }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const thumbprint = putInStore();
    try {
      const file = path.join(folder, "contract.pdf");
      copyFileSync(corpus("benign/single-page.pdf"), file);
      const page = await launch(file);
      await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

      const dialog = await openDialog(page);
      await expect(dialog.getByRole("radio", { name: t.sourceStore })).toBeChecked();
      // The computer may have other certificates: this one is chosen by its name.
      await dialog.getByRole("radio", { name: SIGNER, exact: true }).check();
      await expect(dialog.getByLabel(t.passwordLabel, { exact: true })).toHaveCount(0);
      await dialog.getByRole("button", { name: t.start }).click();

      const copy = path.join(folder, "contract（已簽署）.pdf");
      await answerFileDialog(page, { path: copy });
      // Signed, the dialog says so in its title: it is found by that one.
      const done = page.getByRole("dialog", { name: t.resultTitle });
      await expect(done.getByRole("status")).toContainText(t.result("contract（已簽署）.pdf"));
      await done.getByRole("button", { name: t.close }).click();
      await expect(page.getByRole("tab", { name: /contract（已簽署）\.pdf/ })).toHaveAttribute("aria-selected", "true");
      const banner = page.getByRole("region", { name: strings.signatures.label });
      await expect(banner).toHaveAttribute("data-signatures", "unconfirmed");
      expect(readFileSync(copy).subarray(0, readFileSync(file).length).equals(readFileSync(file))).toBe(true);

      // Re-opening the signing dialog selects the same certificate by default and marks it as last used.
      await expect(done).toHaveCount(0);
      const dialogAgain = await openDialog(page);
      await expect(dialogAgain.getByRole("radio", { name: t.sourceStore })).toBeChecked();
      await expect(dialogAgain.getByRole("radio", { name: SIGNER, exact: true })).toBeChecked();
      await expect(dialogAgain).toContainText(t.lastUsed);
      await page.keyboard.press("Escape");
      await expect(dialogAgain).toHaveCount(0);

      // Settings allows forgetting the remembered certificate.
      await page.getByRole("button", { name: strings.toolbar.more }).click();
      await page.getByRole("menuitem", { name: strings.menu.settings }).click();
      const settingsDialog = page.getByRole("dialog", { name: strings.settings.title });
      const signaturesRegion = settingsDialog.getByRole("region", { name: strings.settings.signatures.title });
      const forgetButton = signaturesRegion.getByRole("button", {
        name: strings.settings.signatures.forgetLastCertificate,
      });
      await expect(forgetButton).toBeEnabled();
      await forgetButton.click();
      await expect(signaturesRegion.getByRole("status")).toContainText(
        strings.settings.signatures.lastCertificateForgotten,
      );
      await expect(forgetButton).toBeDisabled();
      await page.keyboard.press("Escape");
      await expect(settingsDialog).toHaveCount(0);

      const dialogAfterForget = await openDialog(page);
      await expect(dialogAfterForget.getByRole("radio", { name: SIGNER, exact: true })).toBeVisible();
      await expect(dialogAfterForget).not.toContainText(t.lastUsed);
    } finally {
      takeOutOfStore(thumbprint);
    }
  });

  test("a wrong password says only that, and nothing is written", async ({ launch }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const page = await launch(corpus("benign/single-page.pdf"));
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    await chooseCertificate(page, "signer.pfx");
    const field = dialog.getByLabel(t.passwordLabel, { exact: true });
    await field.fill("not the password");
    await dialog.getByRole("button", { name: t.start }).click();
    // Asked before the save dialog: no file is picked, and none is written.
    await expect(dialog.getByRole("alert")).toHaveText(strings.error.messages.certificateUnreadable);
    await expect(field).toHaveValue("");
    expect(existsSync(path.join(folder, "single-page（已簽署）.pdf"))).toBe(false);

    // An expired certificate is refused too, with its reason.
    await chooseCertificate(page, "expired.pfx");
    await field.fill(PASSWORD);
    await dialog.getByRole("button", { name: t.start }).click();
    await expect(dialog.getByRole("alert")).toHaveText(strings.error.messages.certificateExpired);
  });

  test("a document with changes not saved is not signed: the file would not have them", async ({ launch }) => {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    // Page 1 turned through the app's IPC, as saving.spec.ts does: a change not in the file.
    const doc = Number(await firstPage(page).getAttribute("data-doc"));
    await page.evaluate(async (doc) => {
      await (window as unknown as TauriWindow).__TAURI_INTERNALS__.invoke("apply_edit", {
        args: { doc, edit: { kind: "rotatePages", pages: [0], by: "cw90" } },
      });
    }, doc);
    await expect(page.getByRole("tab", { name: new RegExp(`${strings.tabs.unsaved}$`) })).toBeVisible();

    const dialog = await openDialog(page);
    await expect(dialog.getByRole("alert")).toHaveText(t.unsaved);
    await expect(dialog.getByRole("button", { name: t.start })).toHaveCount(0);
  });

  test("signs visibly with a saved signature image (#744)", async ({ launch }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const file = path.join(folder, "contract-pic.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const before = sha256(file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    await chooseCertificate(page, "signer.pfx");
    await dialog.getByLabel(t.passwordLabel, { exact: true }).fill(PASSWORD);

    await dialog.getByRole("checkbox", { name: t.usePicture }).check();
    await dialog.getByRole("button", { name: t.createPicture }).click();
    const createDialog = page.getByRole("dialog", { name: t.createPictureTitle });
    await expect(createDialog).toBeVisible();

    const pad = createDialog.getByLabel(strings.savedSignatures.padAriaLabel);
    const padBox = await pad.boundingBox();
    if (!padBox) throw new Error("pad is not visible");
    await page.mouse.move(padBox.x + 25, padBox.y + 25);
    await page.mouse.down();
    await page.mouse.move(padBox.x + 110, padBox.y + 65);
    await page.mouse.up();
    await createDialog.getByRole("button", { name: strings.savedSignatures.saveDrawn }).click();

    await expect(createDialog).toHaveCount(0);
    await expect(dialog.getByRole("radio", { name: t.pictureItemLabel(0) })).toBeChecked();

    await dialog.getByRole("button", { name: t.start }).click();
    const copy = path.join(folder, "contract-pic（已簽署）.pdf");
    await answerFileDialog(page, { path: copy });

    const done = page.getByRole("dialog", { name: t.resultTitle });
    await expect(done.getByRole("status")).toContainText(t.result("contract-pic（已簽署）.pdf"));
    await done.getByRole("button", { name: t.done }).click();

    await expect(page.getByRole("tab", { name: /contract-pic（已簽署）\.pdf/ })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    await expect(page.getByRole("region", { name: strings.signatures.label })).toHaveAttribute(
      "data-signatures",
      "unconfirmed",
    );

    expect(sha256(file)).toBe(before);
    const signed = readFileSync(copy);
    expect(signed.subarray(0, original.length).equals(original)).toBe(true);
    expect(signed.subarray(original.length).includes("/Image")).toBe(true);
    expect(signed.includes(PASSWORD)).toBe(false);
  });

  test("an encrypted document is not offered signing", async ({ launch }) => {
    const page = await launch(corpus("benign/encrypted-aes256.pdf"));
    const field = page.getByLabel(strings.password.label, { exact: true });
    await field.fill("user");
    await field.press("Enter");
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    const item = page.getByRole("menuitem", { name: new RegExp(strings.menu.sign.replace("…", "")) });
    await expect(item).toBeDisabled();
    await expect(item).toContainText(t.encryptedShort);
  });

  test("certifying a document opens the copy showing certification and permitted changes (#903)", async ({
    launch,
  }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const file = path.join(folder, "certified.pdf");
    copyFileSync(corpus("benign/single-page.pdf"), file);
    const before = sha256(file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    await chooseCertificate(page, "signer.pfx");
    await dialog.getByLabel(t.passwordLabel, { exact: true }).fill(PASSWORD);

    const certify = dialog.getByRole("checkbox", { name: t.certifyLabel });
    await expect(certify).toBeEnabled();
    await expect(certify).not.toBeChecked();
    await certify.check();
    await expect(dialog.getByRole("radio", { name: t.certifyLevels.fillForms.label })).toBeChecked();

    await dialog.getByRole("button", { name: t.start }).click();
    const copy = path.join(folder, "certified（已簽署）.pdf");
    await answerFileDialog(page, { path: copy });

    const done = page.getByRole("dialog", { name: t.resultTitle });
    await expect(done.getByRole("status")).toContainText(t.result("certified（已簽署）.pdf"));
    await done.getByRole("button", { name: t.done }).click();

    await expect(page.getByRole("tab", { name: /certified（已簽署）\.pdf/ })).toHaveAttribute("aria-selected", "true");
    const banner = page.getByRole("region", { name: strings.signatures.label });
    await expect(banner).toHaveAttribute("data-signatures", "unconfirmed");
    await banner.getByRole("button", { name: strings.signatures.details }).click();
    const panel = page.getByRole("complementary", { name: strings.signatures.detailsTitle });
    await expect(panel).toContainText(strings.signatures.status.unconfirmed);
    await expect(panel).toContainText(SIGNER);
    await expect(panel).toContainText(strings.signatures.certification);
    await expect(panel).toContainText(strings.signatures.certificationLevel.fillForms);

    // Reopening the signing dialog on the /P 2 certified copy disables certification with its reason.
    const secondDialog = await openDialog(page);
    const secondCertify = secondDialog.getByRole("checkbox", { name: t.certifyLabel });
    await expect(secondCertify).toBeDisabled();
    await expect(secondDialog).toContainText(t.cannotCertify.alreadyCertified);
    await secondDialog.getByRole("button", { name: t.cancel }).click();

    expect(sha256(file)).toBe(before);
    const signed = readFileSync(copy);
    expect(signed.subarray(0, original.length).equals(original)).toBe(true);
    expect(signed.includes(PASSWORD)).toBe(false);
    expect(await page.content()).not.toContain(PASSWORD);
  });

  test("certifies in an existing empty field, and the document's other field can still be signed (#903)", async ({
    launch,
  }) => {
    test.skip(!MAY_IMPORT, WHY_NOT);
    const file = path.join(folder, "contract.pdf");
    copyFileSync(corpus("benign/signature-fields-two-pages.pdf"), file);
    const before = sha256(file);
    const original = readFileSync(file);
    const page = await launch(file);
    await expect(firstPage(page)).toHaveAttribute("data-state", "ready");

    const dialog = await openDialog(page);
    await expect(dialog.getByRole("radio", { name: t.fieldLabel("Page1Sig", 1) })).toBeChecked();
    await chooseCertificate(page, "signer.pfx");
    await dialog.getByLabel(t.passwordLabel, { exact: true }).fill(PASSWORD);
    await dialog.getByRole("checkbox", { name: t.certifyLabel }).check();
    await dialog.getByRole("button", { name: t.start }).click();

    const copy = path.join(folder, "contract（已簽署）.pdf");
    await answerFileDialog(page, { path: copy });
    const done = page.getByRole("dialog", { name: t.resultTitle });
    await expect(done.getByRole("status")).toContainText(t.result("contract（已簽署）.pdf"));
    await done.getByRole("button", { name: t.done }).click();

    await expect(page.getByRole("tab", { name: /contract（已簽署）\.pdf/ })).toHaveAttribute("aria-selected", "true");
    const banner = page.getByRole("region", { name: strings.signatures.label });
    await expect(banner).toHaveAttribute("data-signatures", "unconfirmed");
    await banner.getByRole("button", { name: strings.signatures.details }).click();
    const panel = page.getByRole("complementary", { name: strings.signatures.detailsTitle });
    await expect(panel).toContainText("Page1Sig");
    await expect(panel).toContainText(strings.signatures.certificationLevel.fillForms);

    // The certified copy cannot be certified again; the field left is offered for a signature.
    const second = await openDialog(page);
    await expect(second.getByRole("radio", { name: t.fieldLabel("Page2Sig", 2) })).toBeChecked();
    await expect(second.getByRole("radio", { name: t.fieldLabel("Page1Sig", 1) })).toHaveCount(0);
    await expect(second.getByRole("checkbox", { name: t.certifyLabel })).toBeDisabled();
    await expect(second).toContainText(t.cannotCertify.alreadyCertified);
    await second.getByRole("button", { name: t.cancel }).click();

    expect(sha256(file)).toBe(before);
    const signed = readFileSync(copy);
    expect(signed.subarray(0, original.length).equals(original)).toBe(true);
    expect(signed.includes("Signature1")).toBe(false);
  });
});
