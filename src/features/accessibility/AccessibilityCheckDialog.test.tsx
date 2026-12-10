import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { AccessibilityCheckDialog } from "@/features/accessibility/AccessibilityCheckDialog";
import type { AccessibilityCheckApi } from "@/features/accessibility/api";
import { strings } from "@/i18n";
import { type AccessibilityReport, LIMITS } from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const t = strings.accessibilityCheck;

const sampleReport: AccessibilityReport = {
  items: [
    { id: "tagged", status: "pass", count: 0, pages: [], pagesTruncated: false },
    { id: "title", status: "fail", count: 1, pages: [], pagesTruncated: false },
    { id: "language", status: "pass", count: 0, pages: [], pagesTruncated: false },
    {
      id: "extractableText",
      status: "fail",
      count: 2,
      pages: [1, 4],
      pagesTruncated: false,
    },
    { id: "figureAltText", status: "unchecked", count: 0, pages: [], pagesTruncated: false },
    { id: "bookmarks", status: "notApplicable", count: 0, pages: [], pagesTruncated: false },
    { id: "permissions", status: "pass", count: 0, pages: [], pagesTruncated: false },
    {
      id: "formFieldDescriptions",
      status: "fail",
      count: LIMITS.maxAccessibilityPages + 3,
      pages: [0, 2],
      pagesTruncated: true,
    },
    { id: "tabOrder", status: "pass", count: 0, pages: [], pagesTruncated: false },
    { id: "tableHeaders", status: "notApplicable", count: 0, pages: [], pagesTruncated: false },
  ],
};

describe("AccessibilityCheckDialog (B8-04, #834)", () => {
  it("shows summary, all statuses, fix guidance, manual checks, and passes axe", async () => {
    const api: AccessibilityCheckApi = {
      checkAccessibility: vi.fn().mockResolvedValue(sampleReport),
    };
    const { baseElement } = render(
      <AccessibilityCheckDialog open onOpenChange={vi.fn()} doc={7} api={api} />,
    );

    expect(api.checkAccessibility).toHaveBeenCalledWith(7);
    expect(await screen.findByText(t.summary(4, 3, 2, 1))).toBeInTheDocument();

    // All 10 checks are rendered
    const list = screen.getByRole("list", { name: t.title });
    expect(within(list).getAllByRole("listitem")).toHaveLength(10);

    // Count & fix guidance shown for failing extractableText (mentions searchable PDF)
    const extractItem = list.querySelector('[data-check-id="extractableText"]') as HTMLElement;
    expect(within(extractItem).getByText(t.countPages(2))).toBeInTheDocument();
    expect(within(extractItem).getByText(t.items.extractableText.fix)).toBeInTheDocument();

    // Unchecked explanation shown
    const figureItem = list.querySelector('[data-check-id="figureAltText"]') as HTMLElement;
    expect(within(figureItem).getByText(t.uncheckedReason)).toBeInTheDocument();

    // Truncation notice shown when pagesTruncated is true
    const formItem = list.querySelector('[data-check-id="formFieldDescriptions"]') as HTMLElement;
    expect(
      within(formItem).getByText(t.morePages(LIMITS.maxAccessibilityPages)),
    ).toBeInTheDocument();

    // Manual checks section present
    expect(screen.getByText(t.manualTitle)).toBeInTheDocument();
    expect(screen.getByText(t.manualNote)).toBeInTheDocument();

    await expectAccessible(baseElement);
  });

  it("jumps to 1-based page and closes when clicking or pressing Enter on a page button", async () => {
    const user = userEvent.setup();
    const onOpenChange = vi.fn();
    const onJumpToPage = vi.fn();
    const api: AccessibilityCheckApi = {
      checkAccessibility: vi.fn().mockResolvedValue(sampleReport),
    };

    render(
      <AccessibilityCheckDialog
        open
        onOpenChange={onOpenChange}
        doc={1}
        api={api}
        onJumpToPage={onJumpToPage}
      />,
    );

    const page5Button = await screen.findByRole("button", { name: t.jumpToPageLabel(5) });
    page5Button.focus();
    await user.keyboard("{Enter}");

    expect(onJumpToPage).toHaveBeenCalledWith(5);
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("shows an error alert if the worker request fails", async () => {
    const api: AccessibilityCheckApi = {
      checkAccessibility: vi.fn().mockRejectedValue({ code: "corrupted", message: "bad pdf" }),
    };
    render(<AccessibilityCheckDialog open onOpenChange={vi.fn()} doc={1} api={api} />);

    expect(await screen.findByRole("alert")).toHaveTextContent(t.loadError);
  });
});
