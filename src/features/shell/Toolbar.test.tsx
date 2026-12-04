import { render, screen, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";

import { TooltipProvider } from "@/components/ui/tooltip";
import { Toolbar, type ToolbarProps } from "@/features/shell/Toolbar";
import { strings } from "@/i18n";

function renderFullToolbar(props: Partial<ToolbarProps> = {}) {
  const defaultProps: ToolbarProps = {
    document: { pageCount: 5, currentPage: 1, zoom: 100 },
    sidebarOpen: false,
    searchOpen: false,
    readAloudOpen: false,
    theme: "system",
    onToggleSidebar: vi.fn(),
    onOpen: vi.fn(),
    onGoToPage: vi.fn(),
    onZoomIn: vi.fn(),
    onZoomOut: vi.fn(),
    onZoomChange: vi.fn(),
    onRotate: vi.fn(),
    onSearch: vi.fn(),
    onReadAloud: vi.fn(),
    onThemeChange: vi.fn(),
    onShowShortcuts: vi.fn(),
    onShowAbout: vi.fn(),
    onSetDefault: vi.fn(),
    onEditPageText: vi.fn(),
    highlight: { color: "yellow", onClick: vi.fn() },
    underline: { color: "yellow", onClick: vi.fn() },
    strikeOut: { color: "yellow", onClick: vi.fn() },
    squiggly: { color: "yellow", onClick: vi.fn() },
    pen: { active: false, color: "black", width: "medium", onToggle: vi.fn(), onColor: vi.fn(), onWidth: vi.fn() },
    shape: {
      active: false,
      kind: "rectangle",
      color: "black",
      width: "medium",
      cloudy: false,
      onToggle: vi.fn(),
      onKind: vi.fn(),
      onColor: vi.fn(),
      onWidth: vi.fn(),
      onCloudy: vi.fn(),
    },
    stamp: { active: null, onChoose: vi.fn(), onPick: vi.fn(), onSignature: vi.fn() },
    textBox: { active: false, onToggle: vi.fn() },
    link: { active: false, onToggle: vi.fn() },
    redact: { active: false, onToggle: vi.fn() },
    ...props,
  };

  return render(
    <TooltipProvider>
      <Toolbar {...defaultProps} />
    </TooltipProvider>,
  );
}

describe("Toolbar layout groups and button order", () => {
  it("renders left and right groups inside role=toolbar with unchanged button order", () => {
    renderFullToolbar();

    const toolbar = screen.getByRole("toolbar");
    const leftGroup = toolbar.querySelector<HTMLElement>('[data-toolbar-group="left"]');
    const rightGroup = toolbar.querySelector<HTMLElement>('[data-toolbar-group="right"]');
    expect(leftGroup).not.toBeNull();
    expect(rightGroup).not.toBeNull();

    const leftNames = within(leftGroup!)
      .getAllByRole("button")
      .map((button) => button.getAttribute("aria-label"));
    const rightNames = within(rightGroup!)
      .getAllByRole("button")
      .map((button) => button.getAttribute("aria-label"));
    const allNames = within(toolbar)
      .getAllByRole("button")
      .map((button) => button.getAttribute("aria-label"));

    const expectedLeft = [
      strings.toolbar.toggleSidebar,
      strings.toolbar.open,
      strings.toolbar.historyBack,
      strings.toolbar.historyForward,
      strings.toolbar.zoomOut,
      strings.toolbar.zoomIn,
      strings.toolbar.rotateCcw,
      strings.toolbar.rotateCw,
    ];
    const expectedRight = [
      strings.toolbar.highlight(strings.annotations.colors.yellow),
      strings.toolbar.underline(strings.annotations.colors.yellow),
      strings.toolbar.strikeOut(strings.annotations.colors.yellow),
      strings.toolbar.squiggly(strings.annotations.colors.yellow),
      strings.annotations.pen,
      strings.annotations.penStyle,
      strings.annotations.shapeWithKind(strings.annotations.shape, strings.annotations.shapeKinds.rectangle),
      strings.annotations.shapeStyle,
      strings.annotations.stamp,
      strings.annotations.textBox,
      strings.editText.tool,
      strings.links.tool,
      strings.redaction.tool,
      strings.toolbar.readAloud,
      strings.toolbar.search,
      strings.toolbar.more,
    ];

    expect(leftNames).toEqual(expectedLeft);
    expect(rightNames).toEqual(expectedRight);
    expect(allNames).toEqual([...expectedLeft, ...expectedRight]);
  });
});
