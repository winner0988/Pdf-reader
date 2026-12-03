import { strings } from "../../src/i18n/zh-TW";
import { corpus, expect, test } from "./app";

test("toolbar controls fit within the viewport without horizontal page scroll (#781)", async ({ launch }) => {
  const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
  await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");

  const { scrollWidth, clientWidth, innerWidth, overflowing } = await page.evaluate(() => {
    const se = document.scrollingElement ?? document.documentElement;
    const toolbar = document.querySelector('[data-region="toolbar"]');
    const controls = toolbar
      ? Array.from(toolbar.querySelectorAll<HTMLElement>("button, select, input"))
      : [];
    const overflowingControls = controls
      .filter((el) => {
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0 && rect.right > window.innerWidth;
      })
      .map((el) => ({
        label: el.getAttribute("aria-label") ?? el.tagName.toLowerCase(),
        right: Math.round(el.getBoundingClientRect().right),
      }));
    return {
      scrollWidth: se.scrollWidth,
      clientWidth: se.clientWidth,
      innerWidth: window.innerWidth,
      overflowing: overflowingControls,
    };
  });

  const detail = `scrollWidth=${scrollWidth}, clientWidth=${clientWidth}, innerWidth=${innerWidth}, overflowing=${overflowing.map((c) => `${c.label}@${c.right}`).join(", ")}`;
  expect(scrollWidth, `page overflows horizontally: ${detail}`).toBeLessThanOrEqual(clientWidth);
  expect(overflowing, `toolbar controls overflow viewport: ${detail}`).toEqual([]);
});
