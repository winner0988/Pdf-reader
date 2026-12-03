import { strings } from "../../src/i18n/zh-TW";
import { corpus, expect, test } from "./app";

test("toolbar controls fit within the viewport without horizontal page scroll (#781)", async ({ launch }) => {
  const page = await launch(corpus("benign/mixed-text-zh-en.pdf"));
  await expect(page.getByRole("img", { name: strings.canvas.page(1) })).toHaveAttribute("data-state", "ready");

  const metrics = await page.evaluate(() => {
    const se = document.scrollingElement ?? document.documentElement;
    const toolbar = document.querySelector<HTMLElement>('[data-region="toolbar"]');
    const leftGroup = toolbar?.querySelector<HTMLElement>('[data-toolbar-group="left"]');
    const rightGroup = toolbar?.querySelector<HTMLElement>('[data-toolbar-group="right"]');
    const canvas = document.querySelector<HTMLElement>('[data-region="canvas"]');
    const controls = toolbar
      ? Array.from(toolbar.querySelectorAll<HTMLElement>("button, select, input"))
      : [];
    const overflowingControls = controls
      .filter((el) => {
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0 && (rect.right > window.innerWidth || rect.left < 0);
      })
      .map((el) => ({
        label: el.getAttribute("aria-label") ?? el.tagName.toLowerCase(),
        right: Math.round(el.getBoundingClientRect().right),
      }));
    const leftRect = leftGroup?.getBoundingClientRect();
    const rightRect = rightGroup?.getBoundingClientRect();
    const toolbarRect = toolbar?.getBoundingClientRect();
    const canvasRect = canvas?.getBoundingClientRect();
    return {
      scrollWidth: se.scrollWidth,
      clientWidth: se.clientWidth,
      scrollHeight: se.scrollHeight,
      clientHeight: se.clientHeight,
      innerWidth: window.innerWidth,
      overflowing: overflowingControls,
      leftWidth: leftRect ? Math.round(leftRect.width) : 0,
      rightWidth: rightRect ? Math.round(rightRect.width) : 0,
      leftTop: leftRect ? Math.round(leftRect.top) : 0,
      rightTop: rightRect ? Math.round(rightRect.top) : 0,
      toolbarBottom: toolbarRect ? Math.round(toolbarRect.bottom) : 0,
      toolbarHeight: toolbarRect ? Math.round(toolbarRect.height) : 0,
      canvasTop: canvasRect ? Math.round(canvasRect.top) : 0,
    };
  });

  console.log(
    `[toolbar-metrics] leftWidth=${metrics.leftWidth}, rightWidth=${metrics.rightWidth}, sum=${metrics.leftWidth + metrics.rightWidth}, clientWidth=${metrics.clientWidth}, innerWidth=${metrics.innerWidth}, toolbarHeight=${metrics.toolbarHeight}, leftTop=${metrics.leftTop}, rightTop=${metrics.rightTop}`,
  );

  const detail = `scrollWidth=${metrics.scrollWidth}, clientWidth=${metrics.clientWidth}, innerWidth=${metrics.innerWidth}, overflowing=${metrics.overflowing.map((c) => `${c.label}@${c.right}`).join(", ")}`;
  expect(metrics.scrollWidth, `page overflows horizontally: ${detail}`).toBeLessThanOrEqual(metrics.clientWidth);
  expect(metrics.scrollHeight, `page overflows vertically: ${metrics.scrollHeight} > ${metrics.clientHeight}`).toBeLessThanOrEqual(
    metrics.clientHeight,
  );
  expect(metrics.overflowing, `toolbar controls overflow viewport: ${detail}`).toEqual([]);
  expect(metrics.toolbarBottom).toBeLessThanOrEqual(metrics.canvasTop + 1);
});
