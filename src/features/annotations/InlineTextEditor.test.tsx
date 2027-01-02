import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { InlineTextEditor } from "@/features/annotations/InlineTextEditor";
import { KEEP_EDITING } from "@/features/annotations/textBox";

const scope = globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean };

afterEach(() => {
  scope.IS_REACT_ACT_ENVIRONMENT = true;
  cleanup();
});

describe("inline text editor", () => {
  it("has the focus the moment it can be typed in again, so that no Enter is lost (#944)", async () => {
    let answer: (kept: typeof KEEP_EDITING) => void = () => {};
    const onCommit = vi.fn(() => new Promise<typeof KEEP_EDITING>((resolve) => (answer = resolve)));
    render(
      <InlineTextEditor
        mode="edit"
        initialRect={{ x0: 100, y0: 200, x1: 300, y1: 260 }}
        page={{ widthPt: 612, heightPt: 792 }}
        pageIndex={0}
        rotation={0}
        contractRotation="none"
        box={{ top: 0, width: 612, height: 792 }}
        scale={1}
        plainText={{ label: "Line", notice: "", confirmLabel: "OK", cancelLabel: "Cancel", enterCommits: true }}
        onCommit={onCommit}
        onCancel={vi.fn()}
      />,
    );
    const textbox = screen.getByRole<HTMLTextAreaElement>("textbox", { name: "Line" });
    // As in the app: React updates the page first and runs passive effects later.
    scope.IS_REACT_ACT_ENVIRONMENT = false;
    const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!;
    setValue.call(textbox, "Changed");
    textbox.dispatchEvent(new Event("input", { bubbles: true }));
    await vi.waitFor(() => expect(textbox).toHaveValue("Changed"));
    textbox.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    await vi.waitFor(() => expect(textbox).toBeDisabled());
    // The browser takes the focus from a disabled box; jsdom does not.
    textbox.blur();

    const focused = new Promise<boolean>((resolve) => {
      new MutationObserver((_, observer) => {
        if (textbox.disabled) return;
        observer.disconnect();
        resolve(document.activeElement === textbox);
      }).observe(textbox, { attributes: true, attributeFilter: ["disabled"] });
    });
    answer(KEEP_EDITING);
    expect(await focused).toBe(true);
    expect(onCommit).toHaveBeenCalledTimes(1);
  });
});
