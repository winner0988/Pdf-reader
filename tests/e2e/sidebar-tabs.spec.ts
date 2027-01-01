// The tabs of the sidebar stand in two rows (#1011): both inside their list, above what they show.
import { strings } from "../../src/i18n/zh-TW";
import { corpus, expect, test } from "./app";

const TABS = [
  strings.sidebar.outlineTab,
  strings.sidebar.thumbnailsTab,
  strings.sidebar.layersTab,
  strings.sidebar.attachmentsTab,
  strings.redaction.tab,
  strings.sidebar.annotationsTab,
];

test("no tab of the sidebar lies over what is below the tabs (#1011)", async ({ launch }) => {
  const page = await launch(corpus("benign/multi-page-10.pdf"));
  const sidebar = page.getByRole("complementary", { name: strings.sidebar.label });
  const list = sidebar.getByRole("tablist");
  // Beside the page, and over it in a narrow window.
  for (const width of [1100, 800]) {
    await page.setViewportSize({ width, height: 700 });
    await expect(list).toBeVisible();
    for (const name of TABS) {
      const tab = sidebar.getByRole("tab", { name });
      await tab.click();
      await expect(tab).toHaveAttribute("aria-selected", "true");
      // What the tab before it showed is there until it has faded out.
      await expect(sidebar.getByRole("tabpanel")).toHaveCount(1);
      const around = (await list.boundingBox())!;
      for (const other of TABS) {
        const box = (await sidebar.getByRole("tab", { name: other }).boundingBox())!;
        expect(box.y, `${other} at ${width}`).toBeGreaterThanOrEqual(around.y);
        expect(box.y + box.height, `${other} at ${width}`).toBeLessThanOrEqual(around.y + around.height);
      }
      const panel = (await sidebar.getByRole("tabpanel").boundingBox())!;
      expect(panel.y, `what ${name} shows at ${width}`).toBeGreaterThanOrEqual(around.y + around.height);
    }
  }
});
