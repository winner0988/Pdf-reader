import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";

import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { useShortcuts } from "@/features/shortcuts/useShortcuts";

function Page({ firstPage, lastPage, historyBack, historyForward, onKeyDown }: Record<string, () => void>) {
  useShortcuts({ firstPage, lastPage, historyBack, historyForward });
  return (
    <Dialog open>
      <DialogContent onKeyDown={onKeyDown}>
        <DialogTitle>Title</DialogTitle>
        <button type="button">Inside</button>
      </DialogContent>
    </Dialog>
  );
}

it("keeps Home, End and the arrow keys pressed in a dialog from the page behind it", () => {
  const handlers = { firstPage: vi.fn(), lastPage: vi.fn(), historyBack: vi.fn(), historyForward: vi.fn() };
  const onKeyDown = vi.fn();
  render(<Page {...handlers} onKeyDown={onKeyDown} />);
  const inside = screen.getByRole("button", { name: "Inside" });

  fireEvent.keyDown(inside, { key: "Home" });
  fireEvent.keyDown(inside, { key: "End" });
  fireEvent.keyDown(inside, { key: "ArrowLeft", altKey: true });
  fireEvent.keyDown(inside, { key: "ArrowRight", altKey: true });

  for (const handler of Object.values(handlers)) expect(handler).not.toHaveBeenCalled();
  // The dialog's own handler still sees them.
  expect(onKeyDown).toHaveBeenCalledTimes(4);
});
