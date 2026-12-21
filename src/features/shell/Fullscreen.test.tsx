// F11 pressed again before the window answered the first one (#899).
import { act, fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { demoDocument } from "@/features/shell/demo";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { EditingApi } from "@/features/thumbnails/api";
import type { PageRenderer } from "@/features/viewer/renderer";
import type { WindowApi } from "@/features/window/api";
import { strings } from "@/i18n";

function fakeRenderer(): PageRenderer {
  return {
    render: vi.fn(() => ({
      result: Promise.resolve({ pixels: new Uint8ClampedArray(4), width: 1, height: 1 }),
      cancel: vi.fn(),
    })),
  };
}

function fakeEditingApi(): EditingApi {
  return {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(() => Promise.resolve()),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  };
}

/** A window that answers each request only when the test says so. */
function slowWindow() {
  const answers: { resolve: (on: boolean) => void; reject: (error: Error) => void }[] = [];
  const setFullscreen = vi.fn<WindowApi["setFullscreen"]>(
    () => new Promise((resolve, reject) => answers.push({ resolve, reject })),
  );
  render(
    <ReaderShell
      state={{ kind: "open", document: { ...demoDocument, doc: 1 } }}
      onOpen={vi.fn()}
      renderer={fakeRenderer()}
      windowApi={{ setFullscreen }}
      editingApi={fakeEditingApi()}
      loadingDelayMs={0}
    />,
  );
  return {
    asked: () => setFullscreen.mock.calls.map(([on]) => on),
    answer: (request: number, on: boolean) => act(async () => answers[request]!.resolve(on)),
    fail: (request: number) => act(async () => answers[request]!.reject(new Error("refused"))),
  };
}

const pressF11 = () => fireEvent.keyDown(window, { key: "F11" });

describe("full screen", () => {
  it("a second F11 before the first answer asks to leave, once the first is answered", async () => {
    const window_ = slowWindow();

    pressF11();
    pressF11();
    // The second request waits for the first answer: two in flight could reach the window in
    // either order.
    expect(window_.asked()).toEqual([true]);

    await window_.answer(0, true);
    expect(window_.asked()).toEqual([true, false]);

    await window_.answer(1, false);
    pressF11();
    expect(window_.asked()).toEqual([true, false, true]);
  });

  it("after a refused or failed request, the next F11 goes from what the window last said", async () => {
    const window_ = slowWindow();

    // The window stays as it was although full screen was asked for.
    pressF11();
    await window_.answer(0, false);
    pressF11();
    expect(window_.asked()).toEqual([true, true]);

    // No answer at all: the window's last answer still holds.
    await window_.fail(1);
    pressF11();
    expect(window_.asked()).toEqual([true, true, true]);
  });

  it("F5 right after F11 counts the window as full screen, and closing keeps it so", async () => {
    const window_ = slowWindow();

    pressF11();
    await act(async () => {
      fireEvent.keyDown(window, { key: "F5" });
    });
    const presentation = await screen.findByRole("dialog", { name: strings.presentation.title });
    // Full screen was already asked for: presentation mode asks nothing more.
    expect(window_.asked()).toEqual([true]);

    await window_.answer(0, true);
    await act(async () => {
      fireEvent.keyDown(presentation, { key: "Escape" });
    });
    expect(screen.queryByRole("dialog", { name: strings.presentation.title })).not.toBeInTheDocument();
    // The user's own F11 stays: closing presentation mode does not leave full screen.
    expect(window_.asked()).toEqual([true]);
  });
});
