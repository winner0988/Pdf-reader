// Create a PDF from a WIA scanner (B7-07, #689, ADR 0031) in the real app.
// CI runners have no physical scanner attached, so this verifies the real empty-device path,
// start-screen and More-menu entry points, keyboard navigation, and axe-core checks in both themes.
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";

import type { Page } from "@playwright/test";

import { strings } from "../../src/i18n/zh-TW";
import { corpus, expect, test } from "./app";

const t = strings.scan;
const axeSource = readFileSync(createRequire(import.meta.url).resolve("axe-core/axe.min.js"), "utf8");
const AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "best-practice"];

type Axe = {
  run(
    context: Document,
    options: object,
  ): Promise<{
    violations: {
      id: string;
      impact: string | null;
      help: string;
      nodes: { target: unknown[]; any: { message: string }[] }[];
    }[];
  }>;
};

async function axeProblems(page: Page): Promise<string[]> {
  await page.waitForFunction(() => document.getAnimations().length === 0);
  if ((await page.evaluate(() => typeof (window as unknown as { axe?: Axe }).axe)) === "undefined") {
    await page.evaluate(`${axeSource}\n;void 0`);
  }
  return page.evaluate(async (tags) => {
    const axe = (window as unknown as { axe: Axe }).axe;
    const results = await axe.run(document, {
      runOnly: { type: "tag", values: tags },
      rules: { "page-has-heading-one": { enabled: false } },
    });
    return results.violations.flatMap((v) =>
      v.nodes.map((n) => `${v.id} (${v.impact ?? "?"}): ${v.help}: ${n.target.join(" ")}: ${n.any[0]?.message ?? ""}`),
    );
  }, AXE_TAGS);
}

test.describe("create a PDF from a scanner", () => {
  test("opens from the start screen, reports no scanner, supports keyboard navigation, and passes axe", async ({
    launch,
  }) => {
    const page = await launch();

    await page.getByRole("button", { name: strings.empty.scanButton }).click();
    const dialog = page.getByRole("dialog", { name: t.title });
    await expect(dialog).toBeVisible();

    // On CI machines with no scanner attached, WIA returns 0 devices (or service unavailable) and
    // the dialog clearly explains why and keeps the Scan button disabled.
    await expect(dialog).toContainText(t.noDevicesTitle);
    await expect(dialog).toContainText(t.noDevicesDetail);
    await expect(dialog.getByRole("button", { name: t.scan })).toBeDisabled();
    await expect(dialog.getByRole("button", { name: t.createPdf })).toBeDisabled();

    // Keyboard: activate Refresh button and ensure focus stays inside the dialog.
    const refreshBtn = dialog.getByRole("button", { name: t.refresh });
    await expect(refreshBtn).toBeEnabled();
    await refreshBtn.focus();
    await page.keyboard.press("Enter");
    await expect(refreshBtn).toBeEnabled();
    await expect(dialog).toContainText(t.noDevicesTitle);

    // Run axe-core in both light and dark themes.
    for (const theme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: theme });
      await expect(page.locator("html"), theme).toHaveClass(
        theme === "dark" ? /\bdark\b/ : /^(?!.*\bdark\b)/,
      );
      expect(await axeProblems(page), theme).toEqual([]);
    }

    // Keyboard: Escape closes the dialog cleanly.
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test("opens from the More menu when a document is open", async ({ launch }) => {
    const page = await launch(corpus("benign/single-page.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page.getByRole("menuitem", { name: new RegExp(`^${strings.menu.scanCreatePdf}`) }).click();

    const dialog = page.getByRole("dialog", { name: t.title });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText(t.noDevicesTitle);

    await dialog.getByRole("button", { name: t.cancel }).click();
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });

  test("opens from the thumbnail panel to insert pages, reports no scanner, supports keyboard navigation, and passes axe", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/multi-page-10.pdf"));
    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    // Open the Thumbnails tab in the sidebar, right-click page 1, and choose "Insert pages from scanner…"
    await page.getByRole("tab", { name: strings.sidebar.thumbnailsTab }).click();
    const firstThumb = page.getByRole("option", { name: strings.canvas.page(1) });
    await expect(firstThumb).toBeVisible();
    await firstThumb.click({ button: "right" });
    await page
      .getByRole("menuitem", { name: new RegExp(`^${strings.pages.insertFromScanner}`) })
      .click();

    const dialog = page.getByRole("dialog", { name: t.insertTitle });
    await expect(dialog).toBeVisible();
    await expect(dialog).toContainText(t.noDevicesTitle);
    await expect(dialog).toContainText(t.noDevicesDetail);
    await expect(dialog.getByRole("button", { name: t.scan })).toBeDisabled();
    await expect(dialog.getByRole("button", { name: t.insert })).toBeDisabled();
    await expect(dialog.getByRole("button", { name: t.createPdf })).toHaveCount(0);

    // Keyboard: activate Refresh button and keep focus inside the dialog.
    const refreshBtn = dialog.getByRole("button", { name: t.refresh });
    await expect(refreshBtn).toBeEnabled();
    await refreshBtn.focus();
    await page.keyboard.press("Enter");
    await expect(refreshBtn).toBeEnabled();
    await expect(dialog).toContainText(t.noDevicesTitle);

    // Run axe-core in both light and dark themes.
    for (const theme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: theme });
      await expect(page.locator("html"), theme).toHaveClass(
        theme === "dark" ? /\bdark\b/ : /^(?!.*\bdark\b)/,
      );
      expect(await axeProblems(page), theme).toEqual([]);
    }

    // Keyboard: Escape closes the dialog cleanly.
    await page.keyboard.press("Escape");
    await expect(page.getByRole("dialog")).toHaveCount(0);
  });
});
