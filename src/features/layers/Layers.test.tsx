import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { LayersBanner } from "@/features/layers/LayersBanner";
import { LayersPanel } from "@/features/layers/LayersPanel";
import type { LayersApi } from "@/features/layers/api";
import type { LayersState } from "@/features/layers/useLayers";
import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import { SanitizeDialog } from "@/features/saving/SanitizeDialog";
import { SecurityDetails } from "@/features/security-banner/SecurityDetails";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { ShellDocument } from "@/features/shell/model";
import type { PageRenderer } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type { DocumentId, LayersResult } from "@/ipc/generated/contract";

const sampleResult: LayersResult = {
  entries: [
    { index: 0, name: "Layers Group", depth: 0, kind: "label", visible: false, locked: true },
    { index: 1, name: "Visible Layer", depth: 1, kind: "checkbox", visible: true, locked: false },
    { index: 2, name: "Hidden Layer", depth: 1, kind: "checkbox", visible: false, locked: false },
    { index: 3, name: "Radio Option A", depth: 0, kind: "radiobox", visible: true, locked: false },
    { index: 4, name: "Radio Option B", depth: 0, kind: "radiobox", visible: false, locked: false },
    { index: 5, name: "Locked Layer", depth: 0, kind: "checkbox", visible: true, locked: true },
    { index: 6, name: "", depth: 0, kind: "checkbox", visible: true, locked: false },
  ],
  truncated: true,
  unlistedHiddenCount: 2,
  scanTruncated: false,
};

function makeState(overrides: Partial<LayersState> = {}): LayersState {
  return {
    view: { status: "ready", result: sampleResult },
    toggling: false,
    toggleFailed: false,
    toggle: vi.fn(),
    ...overrides,
  };
}

describe("LayersBanner", () => {
  it("shows the default-hidden count and opens the layers tab or dismisses", async () => {
    const user = userEvent.setup();
    const onOpenLayers = vi.fn();
    const onDismiss = vi.fn();
    render(
      <LayersBanner hiddenCount={3} onOpenLayers={onOpenLayers} onDismiss={onDismiss} />,
    );

    const banner = screen.getByTestId("layers-banner");
    expect(banner).toHaveTextContent("這份文件有 3 個隱藏的圖層");
    expect(banner).toHaveTextContent("分享前淨化");

    await user.click(screen.getByRole("button", { name: strings.layers.openTab }));
    expect(onOpenLayers).toHaveBeenCalledTimes(1);

    await user.click(screen.getByRole("button", { name: strings.layers.dismiss }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("mentions truncation when scanning stopped at the limit", () => {
    render(
      <LayersBanner hiddenCount={10000} truncated onOpenLayers={vi.fn()} onDismiss={vi.fn()} />,
    );
    expect(screen.getByTestId("layers-banner")).toHaveTextContent("這份文件有至少 10000 個隱藏的圖層");
  });
});

describe("LayersPanel", () => {
  it("renders empty, loading, and failed states", () => {
    const { rerender } = render(<LayersPanel layers={makeState({ view: { status: "loading" } })} />);
    expect(screen.getByText(strings.layers.loading)).toBeInTheDocument();

    rerender(<LayersPanel layers={makeState({ view: { status: "failed" } })} />);
    expect(screen.getByText(strings.layers.failed)).toBeInTheDocument();

    rerender(
      <LayersPanel
        layers={makeState({
          view: {
            status: "ready",
            result: { entries: [], truncated: false, unlistedHiddenCount: 0, scanTruncated: false },
          },
        })}
      />,
    );
    expect(screen.getByText(strings.layers.empty)).toBeInTheDocument();
  });

  it("renders labels, checkboxes, radio buttons, locked items, depth indents, and notices", async () => {
    const user = userEvent.setup();
    const toggle = vi.fn();
    render(<LayersPanel layers={makeState({ toggle })} />);

    // Label is plain text (not a checkbox or radio button)
    const label = screen.getByText("Layers Group");
    expect(label).toHaveAttribute("data-layer-kind", "label");
    expect(label.closest("button")).toBeNull();

    // Checkboxes & depth indentation
    const visibleCheckbox = screen.getByRole("checkbox", { name: "Visible Layer" });
    expect(visibleCheckbox).toHaveAttribute("aria-checked", "true");
    expect(visibleCheckbox.closest("li")).toHaveAttribute("data-depth", "1");
    expect(visibleCheckbox.closest("li")).toHaveStyle({ paddingLeft: "16px" });

    const hiddenCheckbox = screen.getByRole("checkbox", { name: "Hidden Layer" });
    expect(hiddenCheckbox).toHaveAttribute("aria-checked", "false");

    // Radio buttons
    const radioA = screen.getByRole("radio", { name: "Radio Option A" });
    const radioB = screen.getByRole("radio", { name: "Radio Option B" });
    expect(radioA).toHaveAttribute("aria-checked", "true");
    expect(radioB).toHaveAttribute("aria-checked", "false");

    // Locked entry is disabled and labelled as locked
    const locked = screen.getByRole("checkbox", { name: /Locked Layer/ });
    expect(locked).toBeDisabled();
    expect(locked).toHaveTextContent(strings.layers.locked);

    // Unnamed entry falls back to unnamed label
    expect(screen.getByRole("checkbox", { name: strings.layers.unnamed })).toBeInTheDocument();

    // Truncated and unlisted hidden notices
    expect(screen.getByTestId("layers-truncated")).toBeInTheDocument();
    expect(screen.getByTestId("layers-unlisted-hidden")).toHaveTextContent("2");

    // Clicking toggles enabled items, never locked items
    await user.click(hiddenCheckbox);
    expect(toggle).toHaveBeenCalledWith(2);

    await user.click(radioB);
    expect(toggle).toHaveBeenCalledWith(4);

    await user.click(locked);
    expect(toggle).toHaveBeenCalledTimes(2);
  });

  it("supports keyboard navigation with ArrowUp, ArrowDown, Home, End, and Enter/Space", async () => {
    const user = userEvent.setup();
    const toggle = vi.fn();
    render(<LayersPanel layers={makeState({ toggle })} />);

    const visibleCheckbox = screen.getByRole("checkbox", { name: "Visible Layer" });
    const hiddenCheckbox = screen.getByRole("checkbox", { name: "Hidden Layer" });
    const radioA = screen.getByRole("radio", { name: "Radio Option A" });
    const radioB = screen.getByRole("radio", { name: "Radio Option B" });
    const unnamed = screen.getByRole("checkbox", { name: strings.layers.unnamed });

    visibleCheckbox.focus();
    expect(visibleCheckbox).toHaveFocus();

    await user.keyboard("{ArrowDown}");
    expect(hiddenCheckbox).toHaveFocus();

    await user.keyboard("{Enter}");
    expect(toggle).toHaveBeenCalledWith(2);

    await user.keyboard("{ArrowDown}");
    expect(radioA).toHaveFocus();

    await user.keyboard("{End}");
    // Skips locked entry (index 5) and lands on last enabled entry (index 6)
    expect(unnamed).toHaveFocus();

    await user.keyboard("{ArrowUp}");
    expect(radioB).toHaveFocus();

    await user.keyboard(" ");
    expect(toggle).toHaveBeenCalledWith(4);

    await user.keyboard("{Home}");
    expect(visibleCheckbox).toHaveFocus();
  });
});

describe("SanitizeDialog and SecurityDetails hidden-layers risk notes", () => {
  it("explains hidden layers remain in file in SanitizeDialog", () => {
    render(
      <SanitizeDialog
        open
        onOpenChange={vi.fn()}
        doc={1 as DocumentId}
        hiddenLayerCount={2}
        onSanitize={vi.fn(() => Promise.resolve(null))}
      />,
    );
    expect(screen.getByTestId("sanitize-hidden-layers-note")).toHaveTextContent("這份文件有 2 個隱藏的圖層");
    expect(screen.getByTestId("sanitize-hidden-layers-note")).toHaveTextContent("淨化不會清除");
  });

  it("explains hidden layers risk and offers Layers tab button in SecurityDetails", async () => {
    const user = userEvent.setup();
    const onOpenLayers = vi.fn();
    render(
      <SecurityDetails
        id="details-1"
        findings={[{ kind: "javaScript", count: 1 }]}
        scanComplete
        hiddenLayerCount={1}
        onOpenLayers={onOpenLayers}
        onClose={vi.fn()}
      />,
    );
    expect(screen.getByText(strings.banner.hiddenLayersTitle)).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: strings.banner.openLayersPanel }));
    expect(onOpenLayers).toHaveBeenCalledTimes(1);
  });
});

describe("ReaderShell layers integration", () => {
  it("opens layers tab from banner, toggles a layer to trigger re-render, and reloads layers when doc changes", async () => {
    const user = userEvent.setup();
    let currentHiddenVisible = false;
    const layersApi: LayersApi = {
      getLayers: vi.fn(async () => ({
        ...sampleResult,
        entries: sampleResult.entries.map((e) =>
          e.index === 2 ? { ...e, visible: currentHiddenVisible } : e,
        ),
      })),
      toggleLayer: vi.fn(async (_doc, index) => {
        if (index === 2) currentHiddenVisible = !currentHiddenVisible;
        return {
          ...sampleResult,
          entries: sampleResult.entries.map((e) =>
            e.index === 2 ? { ...e, visible: currentHiddenVisible } : e,
          ),
        };
      }),
    };
    const renderCalls = vi.fn();
    const renderer: PageRenderer = {
      render: (args) => {
        renderCalls(args);
        return {
          result: Promise.resolve({ width: 10, height: 10, pixels: new Uint8ClampedArray(10 * 10 * 4) }),
          cancel: () => {},
        };
      },
    };
    const makeDoc = (docId: number): ShellDocument => ({
      doc: docId as DocumentId,
      session: 100,
      displayName: "layers-panel.pdf",
      pages: [{ widthPt: 612, heightPt: 792 }],
      findings: [],
      scanComplete: true,
      permissions: ALL_PERMISSIONS,
      hiddenLayerCount: 3,
      hiddenLayersTruncated: false,
    });

    const { rerender } = render(
      <ReaderShell
        state={{ kind: "open", document: makeDoc(1) }}
        onOpen={vi.fn()}
        renderer={renderer}
        layersApi={layersApi}
      />,
    );

    // Banner appears with count 3
    expect(screen.getByTestId("layers-banner")).toHaveTextContent("這份文件有 3 個隱藏的圖層");

    // Click "Open Layers tab" -> sidebar switches to Layers tab and displays entries
    await user.click(screen.getByRole("button", { name: strings.layers.openTab }));
    const hiddenCheckbox = await screen.findByRole("checkbox", { name: "Hidden Layer" });
    expect(hiddenCheckbox).toHaveAttribute("aria-checked", "false");

    // Wait for initial render
    await waitFor(() => expect(renderCalls).toHaveBeenCalled());
    const countBeforeToggle = renderCalls.mock.calls.length;

    // Toggle Hidden Layer -> calls toggleLayer AND triggers re-render
    await user.click(hiddenCheckbox);
    await waitFor(() => {
      expect(screen.getByRole("checkbox", { name: "Hidden Layer" })).toHaveAttribute(
        "aria-checked",
        "true",
      );
    });
    expect(layersApi.toggleLayer).toHaveBeenCalledWith(1, 2);
    await waitFor(() => {
      expect(renderCalls.mock.calls.length).toBeGreaterThan(countBeforeToggle);
    });

    // When doc changes (e.g. undo reopens file and resets layers to defaults), getLayers is called again
    currentHiddenVisible = false;
    rerender(
      <ReaderShell
        state={{ kind: "open", document: makeDoc(2) }}
        onOpen={vi.fn()}
        renderer={renderer}
        layersApi={layersApi}
      />,
    );
    await waitFor(() => {
      expect(layersApi.getLayers).toHaveBeenCalledWith(2);
      expect(screen.getByRole("checkbox", { name: "Hidden Layer" })).toHaveAttribute(
        "aria-checked",
        "false",
      );
    });
  });
});
