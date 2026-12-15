import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { ImportXfdfDialog, type VisibleXfdfImportOutcome } from "@/features/annotations/ImportXfdfDialog";
import { strings } from "@/i18n";
import type { XfdfSkipCounts } from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const ZERO_SKIPS: XfdfSkipCounts = {
  unsupportedKind: 0,
  reply: 0,
  pageOutOfRange: 0,
  invalidGeometry: 0,
  exceedsLimit: 0,
  fontUnavailable: 0,
};

describe("ImportXfdfDialog", () => {
  it("lists import count, style adjustments, all skip reasons, and filename mismatch warning", async () => {
    const onConfirm = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();
    const onFinished = vi.fn();
    const outcome: VisibleXfdfImportOutcome = {
      kind: "ready",
      import: 42,
      count: 6,
      styleAdjusted: 2,
      skipped: {
        unsupportedKind: 1,
        reply: 2,
        pageOutOfRange: 3,
        invalidGeometry: 4,
        exceedsLimit: 5,
        fontUnavailable: 6,
      },
      sourceName: "review-a.pdf",
      documentName: "draft-b.pdf",
      nameMismatch: true,
    };

    const user = userEvent.setup();
    render(
      <ImportXfdfDialog
        outcome={outcome}
        onClose={onClose}
        onConfirm={onConfirm}
        onFinished={onFinished}
      />,
    );

    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent(strings.importXfdf.readyCount(6));
    expect(dialog).toHaveTextContent(strings.importXfdf.styleAdjusted(2));
    expect(dialog).toHaveTextContent(strings.importXfdf.skippedTotal(21));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.unsupportedKind(1));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.reply(2));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.pageOutOfRange(3));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.invalidGeometry(4));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.exceedsLimit(5));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.fontUnavailable(6));
    expect(dialog).toHaveTextContent(strings.importXfdf.nameMismatch("review-a.pdf", "draft-b.pdf"));

    await expectAccessible(dialog);

    const confirmBtn = screen.getByRole("button", { name: strings.importXfdf.confirmAnyway });
    await user.click(confirmBtn);

    expect(onConfirm).toHaveBeenCalledWith(42);
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
      expect(onFinished).toHaveBeenCalledWith(
        "已匯入 6 個註解。（略過 21 個）（2 個換成最接近的樣式）",
      );
    });
  });

  it("omits mismatch warning and uses normal confirm label when filenames match", async () => {
    const onConfirm = vi.fn().mockResolvedValue(undefined);
    const onClose = vi.fn();
    const onFinished = vi.fn();
    const outcome: VisibleXfdfImportOutcome = {
      kind: "ready",
      import: 3,
      count: 2,
      styleAdjusted: 0,
      skipped: ZERO_SKIPS,
      sourceName: "doc.pdf",
      documentName: "doc.pdf",
      nameMismatch: false,
    };

    const user = userEvent.setup();
    render(
      <ImportXfdfDialog
        outcome={outcome}
        onClose={onClose}
        onConfirm={onConfirm}
        onFinished={onFinished}
      />,
    );

    const dialog = await screen.findByRole("dialog");
    expect(dialog).not.toHaveTextContent("位置可能對不上");
    await user.click(screen.getByRole("button", { name: strings.importXfdf.confirm }));

    await waitFor(() => {
      expect(onFinished).toHaveBeenCalledWith("已匯入 2 個註解。");
    });
  });

  it("shows journal limit error and stale document error inline", async () => {
    const user = userEvent.setup();
    const onConfirm = vi
      .fn()
      .mockRejectedValueOnce({ code: "limitExceeded", message: "journal full" })
      .mockRejectedValueOnce({ code: "invalidArgument", message: "stale" });
    const outcome: VisibleXfdfImportOutcome = {
      kind: "ready",
      import: 9,
      count: 1,
      styleAdjusted: 0,
      skipped: ZERO_SKIPS,
      sourceName: null,
      documentName: "doc.pdf",
      nameMismatch: false,
    };

    render(
      <ImportXfdfDialog
        outcome={outcome}
        onClose={vi.fn()}
        onConfirm={onConfirm}
        onFinished={vi.fn()}
      />,
    );

    await user.click(screen.getByRole("button", { name: strings.importXfdf.confirm }));
    expect(await screen.findByRole("alert")).toHaveTextContent(strings.pages.saveFirst);

    await user.click(screen.getByRole("button", { name: strings.importXfdf.confirm }));
    expect(await screen.findByRole("alert")).toHaveTextContent(strings.importXfdf.staleDocument);
  });

  it("explains empty outcome with skip counts and passes axe", async () => {
    const onClose = vi.fn();
    const user = userEvent.setup();
    const outcome: VisibleXfdfImportOutcome = {
      kind: "empty",
      skipped: { ...ZERO_SKIPS, reply: 2, unsupportedKind: 1 },
    };

    render(
      <ImportXfdfDialog
        outcome={outcome}
        onClose={onClose}
        onConfirm={vi.fn()}
        onFinished={vi.fn()}
      />,
    );

    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent(strings.importXfdf.emptyDescription);
    expect(dialog).toHaveTextContent(strings.importXfdf.skippedOnlyTotal(3));
    expect(dialog).toHaveTextContent(strings.importXfdf.skipReasons.reply(2));

    await expectAccessible(dialog);

    // Focus should be inside the dialog and Escape closes it.
    expect(dialog.contains(document.activeElement)).toBe(true);
    await user.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("explains refused outcome (including DOCTYPE and text box journal cap) and passes axe", async () => {
    const { rerender } = render(
      <ImportXfdfDialog
        outcome={{ kind: "refused", reason: "docTypeForbidden" }}
        onClose={vi.fn()}
        onConfirm={vi.fn()}
        onFinished={vi.fn()}
      />,
    );

    const dialog = await screen.findByRole("dialog");
    expect(screen.getByRole("alert")).toHaveTextContent(strings.importXfdf.refusal.docTypeForbidden);
    await expectAccessible(dialog);

    rerender(
      <ImportXfdfDialog
        outcome={{ kind: "refused", reason: "tooManyTextBoxes" }}
        onClose={vi.fn()}
        onConfirm={vi.fn()}
        onFinished={vi.fn()}
      />,
    );

    expect(screen.getByRole("alert")).toHaveTextContent(strings.importXfdf.refusal.tooManyTextBoxes);
  });
});
