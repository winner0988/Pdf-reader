import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import {
  ImportFormDataDialog,
  type VisibleFormDataImportOutcome,
} from "@/features/forms/ImportFormDataDialog";
import { strings } from "@/i18n";
import type { FormDataRefusalReason } from "@/ipc/generated/contract";

const t = strings.importFormData;

const NONE = {
  unknownField: 0,
  hidden: 0,
  readOnly: 0,
  button: 0,
  signature: 0,
  password: 0,
  invalidValue: 0,
};

function show(outcome: VisibleFormDataImportOutcome, onConfirm = vi.fn(() => Promise.resolve())) {
  const onClose = vi.fn();
  const onFinished = vi.fn();
  const dialog = (next: VisibleFormDataImportOutcome | null) => (
    <ImportFormDataDialog outcome={next} onClose={onClose} onConfirm={onConfirm} onFinished={onFinished} />
  );
  const view = render(dialog(outcome));
  return {
    onClose,
    onConfirm,
    onFinished,
    user: userEvent.setup(),
    update: (next: VisibleFormDataImportOutcome | null) => view.rerender(dialog(next)),
  };
}

const ready = (extra: object = {}): VisibleFormDataImportOutcome => ({
  kind: "ready",
  import: 3,
  count: 4,
  skipped: NONE,
  ignored: 0,
  sourceName: null,
  documentName: "form.pdf",
  nameMismatch: false,
  ...extra,
});

describe("ImportFormDataDialog", () => {
  it("lists every reason a field is skipped for, what is never read, and asks about another name", () => {
    show(
      ready({
        skipped: {
          unknownField: 1,
          hidden: 2,
          readOnly: 3,
          button: 4,
          signature: 5,
          password: 6,
          invalidValue: 7,
        },
        ignored: 8,
        sourceName: "other.pdf",
        nameMismatch: true,
      }),
    );
    const dialog = screen.getByRole("dialog", { name: t.title });
    expect(dialog).toHaveTextContent(t.readyCount(4));
    expect(dialog).toHaveTextContent(t.skippedTotal(28));
    expect(screen.getAllByRole("listitem").map((item) => item.textContent)).toEqual([
      t.skipReasons.unknownField(1),
      t.skipReasons.hidden(2),
      t.skipReasons.readOnly(3),
      t.skipReasons.button(4),
      t.skipReasons.signature(5),
      t.skipReasons.password(6),
      t.skipReasons.invalidValue(7),
    ]);
    expect(dialog).toHaveTextContent(t.ignored(8));
    expect(screen.getByRole("note")).toHaveTextContent(t.nameMismatch("other.pdf", "form.pdf"));
    expect(screen.getByRole("button", { name: t.confirmAnyway })).toBeEnabled();
  });

  it("says nothing of what is not there", () => {
    show(ready({ sourceName: "form.pdf" }));
    expect(screen.queryByRole("listitem")).not.toBeInTheDocument();
    expect(screen.queryByRole("note")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: t.confirm })).toBeEnabled();
  });

  it("closes and reports once the values are in", async () => {
    const { user, onConfirm, onClose, onFinished } = show(ready());
    await user.click(screen.getByRole("button", { name: t.confirm }));
    expect(onConfirm).toHaveBeenCalledExactlyOnceWith(3);
    expect(onClose).toHaveBeenCalledOnce();
    expect(onFinished).toHaveBeenCalledExactlyOnceWith(t.done(4));
  });

  it("stays open with the reason when the values cannot go in", async () => {
    const failing = vi.fn<() => Promise<void>>();
    const { user, onClose, onFinished } = show(ready(), failing);
    for (const [code, message] of [
      ["invalidArgument", t.staleDocument],
      ["limitExceeded", strings.pages.saveFirst],
      ["internal", t.failed],
    ]) {
      failing.mockRejectedValueOnce({ code, message: "" });
      await user.click(screen.getByRole("button", { name: t.confirm }));
      expect(await screen.findByText(message!)).toHaveAttribute("role", "alert");
    }
    expect(onClose).not.toHaveBeenCalled();
    expect(onFinished).not.toHaveBeenCalled();
  });

  it("explains a file without a value for the form", () => {
    show({ kind: "empty", skipped: { ...NONE, unknownField: 2 }, ignored: 0 });
    const dialog = screen.getByRole("dialog", { name: t.emptyTitle });
    expect(dialog).toHaveTextContent(t.skippedOnlyTotal(2));
    expect(dialog).toHaveTextContent(t.skipReasons.unknownField(2));
    expect(screen.queryByRole("button", { name: t.confirm })).not.toBeInTheDocument();
  });

  it("has words of its own for every reason a file is refused for", () => {
    const reasons = Object.keys(t.refusal) as FormDataRefusalReason[];
    const { update } = show({ kind: "refused", reason: reasons[0]! });
    for (const reason of reasons) {
      update({ kind: "refused", reason });
      expect(screen.getByRole("alert")).toHaveTextContent(t.refusal[reason]);
    }
    expect(new Set(Object.values(t.refusal)).size).toBe(reasons.length);
  });
});
