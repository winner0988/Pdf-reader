// Layers (OCG, B5-05, Issue #442) in the real app:
// Opening a file with default-hidden layers shows the hidden-layers banner;
// toggling layers in the sidebar updates the rendered page without modifying the file;
// closing and reopening restores the file's default layer states.
import { strings } from "../../src/i18n/zh-TW";
import { answerFileDialog, corpus, expect, test } from "./app";

/** Reads the RGBA pixel at normalised `(fx, fy)` on page 1's rendered canvas. */
async function pagePixel(page: import("@playwright/test").Page, fx: number, fy: number) {
  return page.evaluate(
    ({ pageLabel, xFrac, yFrac }) => {
      const slot = document.querySelector(`[role="img"][aria-label="${pageLabel}"]`);
      const canvas = slot?.querySelector("canvas");
      if (!canvas || canvas.width === 0 || canvas.height === 0) return null;
      const ctx = canvas.getContext("2d");
      if (!ctx) return null;
      const x = Math.min(canvas.width - 1, Math.max(0, Math.round(canvas.width * xFrac)));
      const y = Math.min(canvas.height - 1, Math.max(0, Math.round(canvas.height * yFrac)));
      const data = ctx.getImageData(x, y, 1, 1).data;
      return [data[0] ?? 0, data[1] ?? 0, data[2] ?? 0];
    },
    { pageLabel: strings.canvas.page(1), xFrac: fx, yFrac: fy },
  );
}

test("shows hidden-layers banner, toggles layers on the page, and keeps file defaults on reopen", async ({
  launch,
}) => {
  const file = corpus("benign/layers-panel.pdf");
  const page = await launch(file);

  await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
    "data-state",
    "ready",
  );

  // Hidden-layers banner reports 3 default-hidden layers (Hidden Layer, Radio Option B, Unlisted Hidden).
  const banner = page.getByTestId("layers-banner");
  await expect(banner).toBeVisible();
  await expect(banner).toContainText("這份文件有 3 個隱藏的圖層");

  // Open the sidebar's Layers tab from the banner.
  await banner.getByRole("button", { name: strings.layers.openTab }).click();
  const panel = page.getByTestId("layers-panel");
  await expect(panel).toBeVisible();
  await expect(panel.getByText("Layers Group")).toBeVisible();
  await expect(panel.getByText("中文圖層")).toBeVisible();
  await expect(panel.getByText("Ctrl Name")).toBeVisible();
  await expect(panel.getByTestId("layers-unlisted-hidden")).toContainText("1");

  const hiddenCheckbox = panel.getByRole("checkbox", { name: "Hidden Layer" });
  const radioA = panel.getByRole("radio", { name: "Radio Option A" });
  const radioB = panel.getByRole("radio", { name: "Radio Option B" });
  const lockedCheckbox = panel.getByRole("checkbox", { name: /Locked Layer/ });

  await expect(hiddenCheckbox).toHaveAttribute("aria-checked", "false");
  await expect(radioA).toHaveAttribute("aria-checked", "true");
  await expect(radioB).toHaveAttribute("aria-checked", "false");
  await expect(lockedCheckbox).toBeDisabled();

  // Hidden Layer red square centre: PDF (410, 440) on 612x792 -> normalised (410/612, 352/792).
  const fx = 410 / 612;
  const fy = 352 / 792;
  await expect
    .poll(async () => pagePixel(page, fx, fy))
    .toEqual([255, 255, 255]);

  // Toggle Hidden Layer ON -> checkbox updates and red square appears on page 1.
  await hiddenCheckbox.click();
  await expect(hiddenCheckbox).toHaveAttribute("aria-checked", "true");
  await expect
    .poll(async () => {
      const px = await pagePixel(page, fx, fy);
      return px !== null && px[0] > 200 && px[1] < 40 && px[2] < 40;
    })
    .toBe(true);

  // Toggle Radio Option B -> Radio Option A turns OFF automatically.
  await radioB.click();
  await expect(radioB).toHaveAttribute("aria-checked", "true");
  await expect(radioA).toHaveAttribute("aria-checked", "false");

  // Toggling is view-only (not an edit): closing the tab succeeds immediately with no unsaved prompt.
  await page.getByRole("button", { name: strings.tabs.close("layers-panel.pdf") }).click();
  await expect(page.getByRole("heading", { name: strings.empty.title })).toBeVisible();

  // Reopen the same file -> default layer states are unchanged.
  await page.getByRole("button", { name: strings.empty.openButton }).click();
  await answerFileDialog(page, { path: file });
  await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute(
    "data-state",
    "ready",
  );
  await page.getByTestId("layers-banner").getByRole("button", { name: strings.layers.openTab }).click();
  await expect(page.getByRole("checkbox", { name: "Hidden Layer" })).toHaveAttribute(
    "aria-checked",
    "false",
  );
  await expect(page.getByRole("radio", { name: "Radio Option A" })).toHaveAttribute(
    "aria-checked",
    "true",
  );
  await expect(page.getByRole("radio", { name: "Radio Option B" })).toHaveAttribute(
    "aria-checked",
    "false",
  );
  await expect
    .poll(async () => pagePixel(page, fx, fy))
    .toEqual([255, 255, 255]);
});
