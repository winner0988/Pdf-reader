// Read-only PDF accessibility check dialog (B8-04, Issue #834):
// Opens failing and passing corpus samples, verifies results, and jumps to a failing page.
import { strings } from "../../src/i18n/zh-TW";
import { corpus, expect, test } from "./app";

const t = strings.accessibilityCheck;

test.describe("PDF accessibility check (B8-04, #834)", () => {
  test("lists all ten failing checks on accessibility-fail-restricted.pdf and jumps to a failing page", async ({
    launch,
  }) => {
    const page = await launch(corpus("benign/accessibility-fail-restricted.pdf"));

    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    // Open "⋯" menu and select "無障礙檢查…"
    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page
      .getByRole("menuitem", { name: new RegExp(`^${strings.menu.accessibilityCheck}`) })
      .click();

    const dialog = page.getByRole("dialog", { name: t.title });
    await expect(dialog).toBeVisible();

    // All 10 checks fail on benign/accessibility-fail.pdf
    await expect(dialog.getByText(t.summary(0, 10, 0, 0))).toBeVisible();
    await expect(dialog.locator('[data-check-id="figureAltText"]')).toHaveAttribute(
      "data-status",
      "fail",
    );
    await expect(dialog.locator('[data-check-id="tableHeaders"]')).toHaveAttribute(
      "data-status",
      "fail",
    );

    // Manual checks note is present
    await expect(dialog.getByText(t.manualTitle)).toBeVisible();

    // Click page 3 button on Figure Alternate Text to jump to page 3
    const figureItem = dialog.locator('[data-check-id="figureAltText"]');
    await figureItem.getByRole("button", { name: t.jumpToPageLabel(3) }).click();

    // Dialog closes and viewer jumps to page 3
    await expect(dialog).not.toBeVisible();
    await expect(page.getByRole("textbox", { name: strings.toolbar.pageNumber })).toHaveValue("3");
  });

  test("reports all ten checks passing on accessibility-pass.pdf", async ({ launch }) => {
    const page = await launch(corpus("benign/accessibility-pass.pdf"));

    await expect(page.getByRole("img", { name: strings.canvas.page(1) }).first()).toHaveAttribute(
      "data-state",
      "ready",
    );

    await page.getByRole("button", { name: strings.toolbar.more }).click();
    await page
      .getByRole("menuitem", { name: new RegExp(`^${strings.menu.accessibilityCheck}`) })
      .click();

    const dialog = page.getByRole("dialog", { name: t.title });
    await expect(dialog).toBeVisible();
    await expect(dialog.getByText(t.summary(10, 0, 0, 0))).toBeVisible();

    await dialog.getByRole("button", { name: t.close }).first().click();
    await expect(dialog).not.toBeVisible();
  });
});
