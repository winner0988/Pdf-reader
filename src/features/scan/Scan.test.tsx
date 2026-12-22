import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { ScanApi } from "@/features/scan/api";
import {
  availableResolutions,
  defaultResolution,
  moveItem,
  rotationDegrees,
  scanCombinationFitsLimit,
} from "@/features/scan/model";
import { ScanDialog } from "@/features/scan/ScanDialog";
import { demoDocument } from "@/features/shell/demo";
import type { ShellState } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";
import type {
  Rotation,
  ScanDevice,
  ScanEvent,
  ScanListResult,
  ScanPageInfo,
} from "@/ipc/generated/contract";
import { expectAccessible } from "@/test/axe";

const t = strings.scan;

// Minimal valid 1x1 PNG bytes for thumbnail data URL conversion.
const TINY_PNG = [
  137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0,
  0, 0, 144, 119, 83, 222, 0, 0, 0, 12, 73, 68, 65, 84, 8, 215, 99, 248, 207, 192, 0, 0, 3, 1, 1,
  0, 24, 221, 141, 176, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

function makeDevice(overrides: Partial<ScanDevice> = {}): ScanDevice {
  return {
    id: "dev-1",
    name: "Test Scanner",
    manufacturer: "TestCo",
    transport: "local",
    busy: false,
    sources: [
      {
        source: "flatbed",
        colorModes: ["color", "grayscale", "bw"],
        resolutions: [150, 300, 600],
        supportsCompressed: true,
        maxWidthMilliIn: 8500,
        maxHeightMilliIn: 11700,
      },
      {
        source: "feeder",
        colorModes: ["color", "grayscale", "bw"],
        resolutions: [150, 300],
        supportsCompressed: true,
        maxWidthMilliIn: 8500,
        maxHeightMilliIn: 14000,
      },
    ],
    ...overrides,
  };
}

function makePage(id: number): ScanPageInfo {
  return {
    id,
    widthPt: 595,
    heightPt: 842,
    rotation: "none",
    thumbnailPng: TINY_PNG,
    thumbnailWidth: 1,
    thumbnailHeight: 1,
  };
}

function fakeScanApi(overrides: Partial<ScanApi> = {}) {
  const api: ScanApi = {
    listDevices: vi.fn<ScanApi["listDevices"]>(() =>
      Promise.resolve({ devices: [makeDevice()], error: null }),
    ),
    startScan: vi.fn<ScanApi["startScan"]>(() => Promise.resolve()),
    cancelScan: vi.fn<ScanApi["cancelScan"]>(() => Promise.resolve()),
    removePage: vi.fn<ScanApi["removePage"]>(() => Promise.resolve()),
    rotatePage: vi.fn<ScanApi["rotatePage"]>((_id, by) => Promise.resolve(by)),
    movePage: vi.fn<ScanApi["movePage"]>(() => Promise.resolve()),
    createPdf: vi.fn<ScanApi["createPdf"]>(() => Promise.resolve({ pages: 1 })),
    prepareInsert: vi.fn<ScanApi["prepareInsert"]>(() =>
      Promise.resolve({ source: 1, pages: 1, hasLayers: false }),
    ),
    closeSession: vi.fn<ScanApi["closeSession"]>(() => Promise.resolve()),
    ...overrides,
  };
  return api;
}

const emptyShell: ShellState = { kind: "empty" };
const openShell: ShellState = { kind: "open", document: { ...demoDocument, doc: 5 } };

describe("scan model helpers", () => {
  it("filters out 600 dpi color A4 on BMP-only devices while keeping 300 dpi and grayscale", () => {
    expect(scanCombinationFitsLimit(600, "color", "a4", false, null, null)).toBe(false);
    expect(scanCombinationFitsLimit(300, "color", "a4", false, null, null)).toBe(true);
    expect(scanCombinationFitsLimit(600, "grayscale", "a4", false, null, null)).toBe(true);
    expect(scanCombinationFitsLimit(600, "bw", "a4", false, null, null)).toBe(true);
    expect(scanCombinationFitsLimit(600, "color", "a4", true, null, null)).toBe(true);

    const bmpOnly = {
      source: "flatbed" as const,
      colorModes: ["color", "grayscale", "bw"] as ("color" | "grayscale" | "bw")[],
      resolutions: [150, 300, 600],
      supportsCompressed: false,
      maxWidthMilliIn: null,
      maxHeightMilliIn: null,
    };
    expect(availableResolutions(bmpOnly, "color", "a4")).toEqual([150, 300]);
    expect(availableResolutions(bmpOnly, "grayscale", "a4")).toEqual([150, 300, 600]);
    expect(defaultResolution([150, 300, 600])).toBe(300);
    expect(defaultResolution([150, 200])).toBe(200);
  });

  it("reorders items and maps rotation degrees", () => {
    expect(moveItem(["a", "b", "c"], 2, 0)).toEqual(["c", "a", "b"]);
    expect(rotationDegrees("none")).toBe(0);
    expect(rotationDegrees("cw90")).toBe(90);
    expect(rotationDegrees("cw180")).toBe(180);
    expect(rotationDegrees("cw270")).toBe(270);
  });
});

describe("scanner entry points in ReaderShell", () => {
  it("opens ScanDialog from the start screen button and hides it when scanApi is absent", async () => {
    const user = userEvent.setup();
    const api = fakeScanApi({
      listDevices: vi.fn<ScanApi["listDevices"]>(() =>
        Promise.resolve({ devices: [], error: null }),
      ),
    });

    const { unmount } = render(
      <ReaderShell state={emptyShell} onOpen={vi.fn()} loadingDelayMs={0} scanApi={api} />,
    );
    await user.click(screen.getByRole("button", { name: strings.empty.scanButton }));
    const dialog = await screen.findByRole("dialog", { name: t.title });
    expect(dialog).toHaveTextContent(t.noDevicesTitle);
    expect(dialog).toHaveTextContent(t.noDevicesDetail);
    unmount();

    render(<ReaderShell state={emptyShell} onOpen={vi.fn()} loadingDelayMs={0} />);
    expect(screen.queryByRole("button", { name: strings.empty.scanButton })).toBeNull();
  });

  it("is offered in the More menu when open, and disabled without scanApi", async () => {
    const user = userEvent.setup();
    const api = fakeScanApi();
    const { unmount } = render(
      <ReaderShell state={openShell} onOpen={vi.fn()} loadingDelayMs={0} scanApi={api} />,
    );
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    await user.click(await screen.findByRole("menuitem", { name: strings.menu.scanCreatePdf }));
    expect(await screen.findByRole("dialog", { name: t.title })).toBeInTheDocument();
    unmount();

    render(<ReaderShell state={openShell} onOpen={vi.fn()} loadingDelayMs={0} />);
    await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
    expect(await screen.findByRole("menuitem", { name: strings.menu.scanCreatePdf })).toHaveAttribute(
      "aria-disabled",
      "true",
    );
  });
});

describe("ScanDialog", () => {
  it("shows empty state and service-unavailable alert cleanly", async () => {
    const api = fakeScanApi({
      listDevices: vi.fn<ScanApi["listDevices"]>(() =>
        Promise.resolve<ScanListResult>({ devices: [], error: "serviceUnavailable" }),
      ),
    });

    render(<ScanDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(
      t.errors.serviceUnavailable,
    );
    expect(dialog).toHaveTextContent(t.noDevicesTitle);
    expect(within(dialog).getByRole("button", { name: t.scan })).toBeDisabled();
    await expectAccessible(document.body);
  });

  it("marks network and eSCL devices and explains Windows WIA transfer", async () => {
    const user = userEvent.setup();
    const api = fakeScanApi({
      listDevices: vi.fn<ScanApi["listDevices"]>(() =>
        Promise.resolve({
          devices: [
            makeDevice({ id: "wsd-1", name: "Office WSD", transport: "network" }),
            makeDevice({ id: "escl-1", name: "Canon eSCL", transport: "mayBeNetwork" }),
            makeDevice({ id: "usb-1", name: "USB Flatbed", transport: "local" }),
          ],
          error: null,
        }),
      ),
    });

    render(<ScanDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    const deviceSelect = await within(dialog).findByLabelText(t.device);
    await waitFor(() => expect(deviceSelect).toBeEnabled());

    // First device is WSD network
    expect(dialog).toHaveTextContent(t.networkNotice);
    expect(deviceSelect).toHaveTextContent(`Office WSD (${t.networkTag})`);

    // Switch to eSCL
    await user.selectOptions(deviceSelect, "escl-1");
    expect(dialog).toHaveTextContent(t.mayBeNetworkNotice);
    expect(deviceSelect).toHaveTextContent(`Canon eSCL (${t.mayBeNetworkTag})`);

    // Switch to USB local
    await user.selectOptions(deviceSelect, "usb-1");
    expect(dialog).not.toHaveTextContent(t.networkNotice);
    expect(dialog).not.toHaveTextContent(t.mayBeNetworkNotice);
  });

  it("hides 600 dpi in color mode for BMP-only devices and restores it in grayscale", async () => {
    const user = userEvent.setup();
    const api = fakeScanApi({
      listDevices: vi.fn<ScanApi["listDevices"]>(() =>
        Promise.resolve({
          devices: [
            makeDevice({
              sources: [
                {
                  source: "flatbed",
                  colorModes: ["color", "grayscale", "bw"],
                  resolutions: [150, 300, 600],
                  supportsCompressed: false,
                  maxWidthMilliIn: null,
                  maxHeightMilliIn: null,
                },
              ],
            }),
          ],
          error: null,
        }),
      ),
    });

    render(<ScanDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    const dpiSelect = await within(dialog).findByLabelText(t.resolution);
    const colorSelect = within(dialog).getByLabelText(t.color);

    await waitFor(() => expect(dpiSelect).toBeEnabled());
    expect(within(dpiSelect).queryByRole("option", { name: t.dpi(600) })).toBeNull();
    expect(within(dpiSelect).getByRole("option", { name: t.dpi(300) })).toBeInTheDocument();

    await user.selectOptions(colorSelect, "grayscale");
    expect(within(dpiSelect).getByRole("option", { name: t.dpi(600) })).toBeInTheDocument();
  });

  it("scans pages, announces progress, supports rotate/reorder/delete by mouse and keyboard, creates PDF, and passes axe", async () => {
    const user = userEvent.setup();
    let nextPageId = 1;
    const onOpenChange = vi.fn();
    const onFinished = vi.fn();
    const rotations = new Map<number, Rotation>();

    const api = fakeScanApi({
      startScan: vi.fn<ScanApi["startScan"]>(async (_args, onEvent) => {
        const id = nextPageId++;
        onEvent({ kind: "progress", pageNumber: id, percent: 50 });
        onEvent({ kind: "pageAdded", page: makePage(id) });
        onEvent({ kind: "finished", added: 1 });
      }),
      rotatePage: vi.fn<ScanApi["rotatePage"]>(async (id, by) => {
        const order: Rotation[] = ["none", "cw90", "cw180", "cw270"];
        const cur = rotations.get(id) ?? "none";
        const next = order[(order.indexOf(cur) + order.indexOf(by)) % 4]!;
        rotations.set(id, next);
        return next;
      }),
      createPdf: vi
        .fn<ScanApi["createPdf"]>()
        .mockResolvedValueOnce(null)
        .mockResolvedValueOnce({ pages: 2 }),
    });

    render(<ScanDialog open onOpenChange={onOpenChange} api={api} onFinished={onFinished} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    const scanBtn = await within(dialog).findByRole("button", { name: t.scan });
    await waitFor(() => expect(scanBtn).toBeEnabled());

    // Scan page 1
    await user.click(scanBtn);
    await within(dialog).findByRole("list", { name: t.pagesListLabel });
    expect(within(dialog).getByRole("button", { name: t.scanAnother })).toBeEnabled();

    // Scan page 2 and page 3
    await user.click(within(dialog).getByRole("button", { name: t.scanAnother }));
    await user.click(within(dialog).getByRole("button", { name: t.scanAnother }));
    let items = within(dialog).getAllByRole("listitem");
    expect(items).toHaveLength(3);

    // Rotate page 1 clockwise
    await user.click(within(dialog).getByRole("button", { name: t.rotateRight(1) }));
    expect(api.rotatePage).toHaveBeenCalledWith(1, "cw90");

    // Move page 2 up via keyboard Alt+ArrowUp
    const moved = items[1]!;
    moved.focus();
    await user.keyboard("{Alt>}{ArrowUp}{/Alt}");
    expect(api.movePage).toHaveBeenCalledWith(2, 0);
    // The moved page takes the focus back in the next frame (handleMove). Let that frame pass:
    // on a slow machine it otherwise lands between the focus on page 3 and the Delete below,
    // and page 2 is deleted instead (#895). Once the order shows, that frame is asked for.
    await waitFor(() => expect(within(dialog).getAllByRole("listitem")[0]).toBe(moved));
    await new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));
    expect(moved).toHaveFocus();

    // Delete page 3 via keyboard Delete
    items = within(dialog).getAllByRole("listitem");
    items[2]!.focus();
    await user.keyboard("{Delete}");
    expect(api.removePage).toHaveBeenCalledWith(3);
    await waitFor(() => expect(within(dialog).getAllByRole("listitem")).toHaveLength(2));

    // Axe accessibility check on populated state
    await expectAccessible(document.body);

    // First Create PDF returns null (user cancelled Save dialog) — dialog stays open
    await user.click(within(dialog).getByRole("button", { name: t.createPdf }));
    await waitFor(() => expect(api.createPdf).toHaveBeenCalledTimes(1));
    expect(onOpenChange).not.toHaveBeenCalled();

    // Second Create PDF succeeds
    await user.click(within(dialog).getByRole("button", { name: t.createPdf }));
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
    expect(onFinished).toHaveBeenCalledWith(t.done(2));
  });

  it("immediately releases controls on cancel and ignores late events from the cancelled transfer", async () => {
    const user = userEvent.setup();
    const lateRef: { emit: ((event: ScanEvent) => void) | null; resolve: (() => void) | null } = {
      emit: null,
      resolve: null,
    };

    const api = fakeScanApi({
      startScan: vi.fn<ScanApi["startScan"]>((_args, onEvent) => {
        lateRef.emit = onEvent;
        onEvent({ kind: "progress", pageNumber: 1, percent: 25 });
        return new Promise<void>((resolve) => {
          lateRef.resolve = resolve;
        });
      }),
    });

    render(<ScanDialog open onOpenChange={vi.fn()} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    const scanBtn = await within(dialog).findByRole("button", { name: t.scan });
    await waitFor(() => expect(scanBtn).toBeEnabled());

    await user.click(scanBtn);
    const cancelScanBtn = await within(dialog).findByRole("button", { name: t.cancelScan });
    expect(within(dialog).getByRole("button", { name: t.scan })).toBeDisabled();

    // Cancel immediately unlocks the dialog even while the backend promise is still pending
    await user.click(cancelScanBtn);
    expect(api.cancelScan).toHaveBeenCalledTimes(1);
    expect(within(dialog).getByRole("button", { name: t.scan })).toBeEnabled();

    // Late pageAdded and promise resolution from the cancelled scan are discarded
    lateRef.emit?.({ kind: "pageAdded", page: makePage(99) });
    lateRef.resolve?.();
    await waitFor(() => expect(within(dialog).queryByRole("list", { name: t.pagesListLabel })).toBeNull());
  });

  it("closes the scan session when the user clicks Cancel", async () => {
    const user = userEvent.setup();
    const onOpenChange = vi.fn();
    const api = fakeScanApi();

    render(<ScanDialog open onOpenChange={onOpenChange} api={api} onFinished={vi.fn()} />);
    const dialog = await screen.findByRole("dialog", { name: t.title });
    await waitFor(() => expect(within(dialog).getByRole("button", { name: t.scan })).toBeEnabled());

    await user.click(within(dialog).getByRole("button", { name: t.cancel }));
    expect(api.closeSession).toHaveBeenCalledTimes(1);
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("inserts scanned pages from the thumbnail menu with an Insert button, keeps pages on limit refusal, and passes axe", async () => {
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(null);
    const user = userEvent.setup();
    let nextPageId = 1;
    const scanApi = fakeScanApi({
      startScan: vi.fn<ScanApi["startScan"]>(async (_args, onEvent) => {
        const id = nextPageId++;
        onEvent({ kind: "pageAdded", page: makePage(id) });
        onEvent({ kind: "finished", added: 1 });
      }),
      prepareInsert: vi
        .fn<ScanApi["prepareInsert"]>()
        .mockRejectedValueOnce({ code: "tooLarge", message: "too large" })
        .mockRejectedValueOnce({ code: "limitExceeded", message: "sources full" })
        .mockResolvedValueOnce({ source: 42, pages: 1, hasLayers: false }),
    });
    const editingApi: EditingApi = {
      applyEdit: vi.fn<EditingApi["applyEdit"]>(() => Promise.resolve()),
      undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
      redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
      recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
      discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
      pickPagesSource: vi.fn(),
      unlockPagesSource: vi.fn(),
    };

    render(
      <ReaderShell
        state={openShell}
        onOpen={vi.fn()}
        loadingDelayMs={0}
        scanApi={scanApi}
        editingApi={editingApi}
      />,
    );

    // Open Thumbnails tab, right-click page 2, choose "Insert pages from scanner…"
    await user.click(screen.getByRole("tab", { name: strings.sidebar.thumbnailsTab }));
    fireEvent.contextMenu(await screen.findByRole("option", { name: strings.canvas.page(2) }));
    await user.click(
      await screen.findByRole("menuitem", { name: new RegExp(`^${strings.pages.insertFromScanner}`) }),
    );

    const dialog = await screen.findByRole("dialog", { name: t.insertTitle });
    // Insert mode uses "Insert", NOT "Create PDF…".
    expect(within(dialog).getByRole("button", { name: t.insert })).toBeDisabled();
    expect(within(dialog).queryByRole("button", { name: t.createPdf })).toBeNull();

    const scanBtn = within(dialog).getByRole("button", { name: t.scan });
    await waitFor(() => expect(scanBtn).toBeEnabled());

    // Scan 2 pages.
    await user.click(scanBtn);
    await within(dialog).findByRole("list", { name: t.pagesListLabel });
    await user.click(within(dialog).getByRole("button", { name: t.scanAnother }));
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(2);

    // Axe accessibility check in insert mode with scanned pages.
    await expectAccessible(document.body);

    // 1st attempt: tooLarge (> 64 MiB) -> dialog stays open, scanned pages preserved, explains batching.
    await user.click(within(dialog).getByRole("button", { name: t.insert }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.insertTooLarge);
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(2);
    expect(editingApi.applyEdit).not.toHaveBeenCalled();

    // 2nd attempt: limitExceeded (> 128 MiB sources) -> dialog stays open, scanned pages preserved.
    await user.click(within(dialog).getByRole("button", { name: t.insert }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.insertSourcesFull);
    expect(within(dialog).getAllByRole("listitem")).toHaveLength(2);

    // Remove one page via keyboard Delete and retry Insert -> succeeds at index 2 (after page 2).
    const items = within(dialog).getAllByRole("listitem");
    items[1]!.focus();
    await user.keyboard("{Delete}");
    await waitFor(() => expect(within(dialog).getAllByRole("listitem")).toHaveLength(1));

    await user.click(within(dialog).getByRole("button", { name: t.insert }));
    await waitFor(() => expect(scanApi.prepareInsert).toHaveBeenLastCalledWith(5));
    await waitFor(() =>
      expect(editingApi.applyEdit).toHaveBeenCalledWith(5, {
        kind: "insertPages",
        at: 2,
        source: 42,
      }),
    );
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t.insertTitle })).toBeNull());
  });
});
