import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import { FormScriptsBar } from "@/features/forms/FormScriptsBar";
import type { FormScriptsView } from "@/features/forms/formScripts";
import { strings } from "@/i18n";

const view: FormScriptsView = { kind: "calculates", status: "off", offered: false, notice: null, blocked: [] };

afterEach(() => vi.restoreAllMocks());

describe("FormScriptsBar", () => {
  it("says by how much it grows and shrinks, for the page to stay where it is (#908)", () => {
    // jsdom has no layout: the bar is 40 pixels high while it says something.
    vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (this: HTMLElement) {
      return this.textContent === "" ? 0 : 40;
    });
    const onResize = vi.fn();
    const bar = (change: Partial<FormScriptsView>) => (
      <FormScriptsBar view={{ ...view, ...change }} onResize={onResize} onTurnOn={vi.fn()} onKeepOff={vi.fn()} onDismiss={vi.fn()} />
    );
    const { rerender } = render(bar({}));
    expect(onResize).not.toHaveBeenCalled();
    rerender(bar({ offered: true }));
    expect(screen.getByRole("button", { name: strings.forms.scripts.turnOn })).toBeInTheDocument();
    rerender(bar({}));
    expect(onResize.mock.calls).toEqual([[40], [-40]]);
  });
});
