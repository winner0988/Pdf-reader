// Create a PDF from a WIA 2.0 scanner (B7-07, #689, ADR 0031).
// Devices, sources, color modes, resolutions (filtered to fit 64 MiB), paper sizes,
// thumbnail management (rotate, reorder, delete — mouse and keyboard), and aria-live announcements.

import {
  ArrowDown,
  ArrowUp,
  RefreshCw,
  RotateCcw,
  RotateCw,
  Trash2,
} from "lucide-react";
import { useCallback, useEffect, useId, useMemo, useRef, useState, type KeyboardEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import type { ScanApi } from "@/features/scan/api";
import {
  availableResolutions,
  defaultResolution,
  moveItem,
  pngBytesToDataUrl,
  rotationDegrees,
} from "@/features/scan/model";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import {
  LIMITS,
  type DocumentId,
  type PagesSource,
  type Rotation,
  type ScanColorMode,
  type ScanDevice,
  type ScanEvent,
  type ScanListResult,
  type ScanPageId,
  type ScanPaperSize,
  type ScanSource,
} from "@/ipc/generated/contract";

const t = strings.scan;

type ScannedPageItem = {
  id: ScanPageId;
  widthPt: number;
  heightPt: number;
  rotation: Rotation;
  thumbnailUrl: string;
};

export type ScanDialogMode =
  | { kind: "create" }
  | {
      kind: "insert";
      doc: DocumentId;
      /** Applies `Edit::InsertPages` once the scan worker attaches the clean source PDF to `doc`. */
      onInsert: (source: PagesSource) => Promise<void>;
    };

export type ScanDialogProps = {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  api: ScanApi;
  /** Create a new PDF (default) or insert scanned pages into an open document. */
  mode?: ScanDialogMode;
  /** Called once the scanned PDF has been saved/opened or inserted. */
  onFinished: (message: string) => void;
};

const PAPER_SIZES: readonly ScanPaperSize[] = ["a4", "letter", "legal", "max"];
const CREATE_MODE: ScanDialogMode = { kind: "create" };

function scanInsertErrorMessage(error: unknown): string {
  const code = errorCodeOf(error);
  if (code === "tooLarge") return t.insertTooLarge;
  if (code === "limitExceeded") return t.insertSourcesFull;
  if (code === "notAllowed") return t.insertNotAllowed;
  return t.insertFailed;
}

export function ScanDialog({ open, onOpenChange, api, mode = CREATE_MODE, onFinished }: ScanDialogProps) {
  if (!open) return null;
  return <ScanDialogBody onOpenChange={onOpenChange} api={api} mode={mode} onFinished={onFinished} />;
}

function formatDeviceLabel(device: ScanDevice): string {
  const tags: string[] = [];
  if (device.transport === "network") tags.push(t.networkTag);
  else if (device.transport === "mayBeNetwork") tags.push(t.mayBeNetworkTag);
  if (device.busy) tags.push(t.busyTag);
  return tags.length > 0 ? `${device.name} (${tags.join(", ")})` : device.name;
}

function ScanDialogBody({
  onOpenChange,
  api,
  mode,
  onFinished,
}: Omit<ScanDialogProps, "open"> & { mode: ScanDialogMode }) {
  const isInsert = mode.kind === "insert";
  const [devices, setDevices] = useState<ScanDevice[]>([]);
  const [loadingDevices, setLoadingDevices] = useState(true);
  const [selectedDeviceId, setSelectedDeviceId] = useState<string>("");
  const [source, setSource] = useState<ScanSource>("flatbed");
  const [colorMode, setColorMode] = useState<ScanColorMode>("color");
  const [paperSize, setPaperSize] = useState<ScanPaperSize>("a4");
  const [dpi, setDpi] = useState<number>(300);

  const [pages, setPages] = useState<ScannedPageItem[]>([]);
  const [scanning, setScanning] = useState(false);
  const [creating, setCreating] = useState(false);
  const [progressText, setProgressText] = useState<string | null>(null);
  const [errorText, setErrorText] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");

  const sessionClosedRef = useRef(false);
  const scanTokenRef = useRef(0);
  const rowRefs = useRef<Map<ScanPageId, HTMLLIElement>>(new Map());

  const deviceId = useId();
  const sourceId = useId();
  const colorId = useId();
  const dpiId = useId();
  const paperId = useId();

  const applyDeviceList = useCallback((result: ScanListResult) => {
    setLoadingDevices(false);
    setDevices(result.devices);
    if (result.error) {
      setErrorText(t.errors[result.error]);
    }
    setSelectedDeviceId((prev) => {
      if (prev && result.devices.some((d) => d.id === prev)) return prev;
      return result.devices[0]?.id ?? "";
    });
  }, []);

  const refreshDevices = useCallback(() => {
    setLoadingDevices(true);
    setErrorText(null);
    api.listDevices().then(applyDeviceList, () => {
      setLoadingDevices(false);
      setDevices([]);
      setErrorText(t.errors.serviceUnavailable);
    });
  }, [api, applyDeviceList]);

  useEffect(() => {
    let active = true;
    api.listDevices().then(
      (result) => {
        if (active) applyDeviceList(result);
      },
      () => {
        if (!active) return;
        setLoadingDevices(false);
        setDevices([]);
        setErrorText(t.errors.serviceUnavailable);
      },
    );
    return () => {
      active = false;
      if (!sessionClosedRef.current) {
        sessionClosedRef.current = true;
        api.closeSession().catch(() => {});
      }
    };
  }, [api, applyDeviceList]);

  const selectedDevice = useMemo(
    () => devices.find((d) => d.id === selectedDeviceId) ?? devices[0] ?? null,
    [devices, selectedDeviceId],
  );

  const selectedSourceCaps = useMemo(() => {
    if (!selectedDevice || selectedDevice.sources.length === 0) return null;
    return (
      selectedDevice.sources.find((s) => s.source === source) ?? selectedDevice.sources[0] ?? null
    );
  }, [selectedDevice, source]);

  const effectiveSource: ScanSource = selectedSourceCaps?.source ?? "flatbed";

  const availableColors = useMemo<ScanColorMode[]>(() => {
    if (!selectedSourceCaps || selectedSourceCaps.colorModes.length === 0) {
      return ["color", "grayscale", "bw"];
    }
    return selectedSourceCaps.colorModes;
  }, [selectedSourceCaps]);

  const effectiveColor: ScanColorMode = availableColors.includes(colorMode)
    ? colorMode
    : (availableColors[0] ?? "color");

  const validResolutions = useMemo<number[]>(() => {
    if (!selectedSourceCaps) return [300];
    return availableResolutions(selectedSourceCaps, effectiveColor, paperSize);
  }, [selectedSourceCaps, effectiveColor, paperSize]);

  const effectiveDpi = useMemo(() => {
    if (validResolutions.includes(dpi)) return dpi;
    return defaultResolution(validResolutions) ?? 300;
  }, [validResolutions, dpi]);

  const busy = scanning || creating;
  const atPageLimit = pages.length >= LIMITS.maxScanPages;
  const canScan =
    !busy &&
    !loadingDevices &&
    selectedDevice !== null &&
    !selectedDevice.busy &&
    validResolutions.length > 0 &&
    !atPageLimit;
  const canCreate = !busy && pages.length > 0;

  const handleScanEvent = useCallback((event: ScanEvent) => {
    switch (event.kind) {
      case "progress":
        setProgressText(t.progress(event.pageNumber, event.percent));
        break;
      case "pageAdded": {
        const url = pngBytesToDataUrl(event.page.thumbnailPng);
        setPages((prev) => {
          const next = [
            ...prev,
            {
              id: event.page.id,
              widthPt: event.page.widthPt,
              heightPt: event.page.heightPt,
              rotation: event.page.rotation,
              thumbnailUrl: url,
            },
          ];
          setAnnouncement(t.pageAddedAnnounce(next.length));
          return next;
        });
        break;
      }
      case "pageFailed":
        setErrorText(
          event.reason === "decodeFailed"
            ? t.pageFailedMessage(event.pageNumber)
            : t.errors[event.reason],
        );
        break;
      case "finished":
        setScanning(false);
        setProgressText(null);
        setAnnouncement(t.scanFinishedAnnounce(event.added));
        break;
      case "failed":
        setScanning(false);
        setProgressText(null);
        setErrorText(t.errors[event.reason]);
        break;
      case "cancelled":
        setScanning(false);
        setProgressText(null);
        setAnnouncement(t.scanCancelledAnnounce);
        break;
    }
  }, []);

  const handleStartScan = () => {
    if (!canScan || !selectedDevice) return;
    const token = ++scanTokenRef.current;
    setScanning(true);
    setErrorText(null);
    setProgressText(t.scanning);
    api
      .startScan(
        {
          deviceId: selectedDevice.id,
          source: effectiveSource,
          colorMode: effectiveColor,
          dpi: effectiveDpi,
          paperSize,
        },
        (event) => {
          if (scanTokenRef.current !== token) return;
          handleScanEvent(event);
        },
      )
      .then(
        () => {
          if (scanTokenRef.current !== token) return;
          setScanning(false);
          setProgressText(null);
        },
        () => {
          if (scanTokenRef.current !== token) return;
          setScanning(false);
          setProgressText(null);
          setErrorText(t.errors.deviceError);
        },
      );
  };

  const handleCancelScan = () => {
    if (!scanning) return;
    // Immediately release UI controls while the hardware transfer drains in the background.
    scanTokenRef.current += 1;
    setScanning(false);
    setProgressText(null);
    setAnnouncement(t.scanCancelledAnnounce);
    api.cancelScan().catch(() => {});
  };

  const handleRotate = (index: number, by: Rotation) => {
    const page = pages[index];
    if (!page || busy) return;
    setErrorText(null);
    api.rotatePage(page.id, by).then(
      (nextRot) => {
        setPages((prev) => prev.map((p) => (p.id === page.id ? { ...p, rotation: nextRot } : p)));
        setAnnouncement(t.rotatedAnnounce(index + 1, rotationDegrees(nextRot)));
      },
      () => {
        setErrorText(t.errors.deviceError);
      },
    );
  };

  const handleMove = (fromIndex: number, toIndex: number) => {
    const page = pages[fromIndex];
    if (!page || busy || fromIndex === toIndex || toIndex < 0 || toIndex >= pages.length) return;
    setErrorText(null);
    api.movePage(page.id, toIndex).then(
      () => {
        setPages((prev) => moveItem(prev, fromIndex, toIndex));
        setAnnouncement(t.movedAnnounce(fromIndex + 1, toIndex + 1));
        requestAnimationFrame(() => {
          rowRefs.current.get(page.id)?.focus();
        });
      },
      () => {
        setErrorText(t.errors.deviceError);
      },
    );
  };

  const handleRemove = (index: number) => {
    const page = pages[index];
    if (!page || busy) return;
    setErrorText(null);
    api.removePage(page.id).then(
      () => {
        setPages((prev) => {
          const next = prev.filter((p) => p.id !== page.id);
          const nextFocus = next[index]?.id ?? next[index - 1]?.id ?? null;
          requestAnimationFrame(() => {
            if (nextFocus !== null) rowRefs.current.get(nextFocus)?.focus();
          });
          return next;
        });
        setAnnouncement(t.removedAnnounce(index + 1));
      },
      () => {
        setErrorText(t.errors.deviceError);
      },
    );
  };

  const handleRowKeyDown = (index: number, event: KeyboardEvent<HTMLLIElement>) => {
    if (busy) return;
    if (event.altKey && event.key === "ArrowUp" && index > 0) {
      event.preventDefault();
      handleMove(index, index - 1);
    } else if (event.altKey && event.key === "ArrowDown" && index < pages.length - 1) {
      event.preventDefault();
      handleMove(index, index + 1);
    } else if (event.key === "Delete") {
      event.preventDefault();
      handleRemove(index);
    }
  };

  const handleCommit = () => {
    if (!canCreate) return;
    setCreating(true);
    setErrorText(null);
    if (mode.kind === "insert") {
      api.prepareInsert(mode.doc).then(
        async (source) => {
          try {
            await mode.onInsert(source);
            sessionClosedRef.current = true;
            setCreating(false);
            onOpenChange(false);
            onFinished(t.insertedDone(source.pages));
          } catch (error) {
            sessionClosedRef.current = true;
            setCreating(false);
            setErrorText(scanInsertErrorMessage(error));
          }
        },
        (error) => {
          setCreating(false);
          setErrorText(scanInsertErrorMessage(error));
        },
      );
      return;
    }
    api.createPdf().then(
      (result) => {
        setCreating(false);
        if (result === null) {
          // User cancelled the Save dialog: keep scanned pages open for another try.
          return;
        }
        sessionClosedRef.current = true;
        onOpenChange(false);
        onFinished(t.done(result.pages));
      },
      () => {
        setCreating(false);
        setErrorText(t.createFailed);
      },
    );
  };

  const handleClose = () => {
    if (creating) return;
    if (!sessionClosedRef.current) {
      sessionClosedRef.current = true;
      api.closeSession().catch(() => {});
    }
    onOpenChange(false);
  };

  const scanButtonLabel =
    pages.length === 0
      ? t.scan
      : effectiveSource === "flatbed"
        ? t.scanAnother
        : t.scanMore;

  const networkNote =
    selectedDevice?.transport === "network"
      ? t.networkNotice
      : selectedDevice?.transport === "mayBeNetwork"
        ? t.mayBeNetworkNotice
        : null;

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) handleClose();
      }}
    >
      <DialogContent className="flex max-h-[85vh] flex-col sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{isInsert ? t.insertTitle : t.title}</DialogTitle>
          <DialogDescription>{isInsert ? t.insertDescription : t.description}</DialogDescription>
        </DialogHeader>

        <div className="flex min-h-0 flex-1 flex-col gap-3 overflow-y-auto pr-1 text-sm">
          {/* Device selector + refresh */}
          <div className="space-y-1.5">
            <label htmlFor={deviceId} className="block font-medium">
              {t.device}
            </label>
            <div className="flex items-center gap-2">
              <select
                id={deviceId}
                disabled={busy || loadingDevices || devices.length === 0}
                value={selectedDevice?.id ?? ""}
                onChange={(e) => setSelectedDeviceId(e.target.value)}
                className="h-9 min-w-0 flex-1 rounded-md border border-input bg-background px-2.5 text-sm disabled:opacity-50"
              >
                {devices.length === 0 ? (
                  <option value="">
                    {loadingDevices ? t.refreshing : t.noDevicesTitle}
                  </option>
                ) : (
                  devices.map((dev) => (
                    <option key={dev.id} value={dev.id}>
                      {formatDeviceLabel(dev)}
                    </option>
                  ))
                )}
              </select>
              <Button
                type="button"
                variant="outline"
                size="sm"
                disabled={busy || loadingDevices}
                onClick={refreshDevices}
              >
                <RefreshCw className="size-4" aria-hidden="true" />
                {t.refresh}
              </Button>
            </div>
          </div>

          {/* Empty state when no scanners are found */}
          {!loadingDevices && devices.length === 0 && (
            <div
              role="note"
              className="space-y-1 rounded-md border bg-muted/40 p-3 text-xs text-muted-foreground"
            >
              <p className="font-medium text-foreground">{t.noDevicesTitle}</p>
              <p>{t.noDevicesDetail}</p>
            </div>
          )}

          {/* Network scanner explanation */}
          {networkNote && (
            <div
              role="note"
              className="rounded-md border border-amber-500/40 bg-amber-500/10 p-2.5 text-xs"
            >
              {networkNote}
            </div>
          )}

          {/* Scan settings */}
          {selectedDevice && (
            <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
              <div className="space-y-1">
                <label htmlFor={sourceId} className="block text-xs font-medium">
                  {t.source}
                </label>
                <select
                  id={sourceId}
                  disabled={busy}
                  value={effectiveSource}
                  onChange={(e) => setSource(e.target.value as ScanSource)}
                  className="h-9 w-full rounded-md border border-input bg-background px-2 text-xs disabled:opacity-50"
                >
                  {selectedDevice.sources.map((s) => (
                    <option key={s.source} value={s.source}>
                      {t.sources[s.source]}
                    </option>
                  ))}
                </select>
              </div>

              <div className="space-y-1">
                <label htmlFor={colorId} className="block text-xs font-medium">
                  {t.color}
                </label>
                <select
                  id={colorId}
                  disabled={busy}
                  value={effectiveColor}
                  onChange={(e) => setColorMode(e.target.value as ScanColorMode)}
                  className="h-9 w-full rounded-md border border-input bg-background px-2 text-xs disabled:opacity-50"
                >
                  {availableColors.map((mode) => (
                    <option key={mode} value={mode}>
                      {t.colors[mode]}
                    </option>
                  ))}
                </select>
              </div>

              <div className="space-y-1">
                <label htmlFor={dpiId} className="block text-xs font-medium">
                  {t.resolution}
                </label>
                <select
                  id={dpiId}
                  disabled={busy || validResolutions.length === 0}
                  value={effectiveDpi}
                  onChange={(e) => setDpi(Number(e.target.value))}
                  className="h-9 w-full rounded-md border border-input bg-background px-2 text-xs disabled:opacity-50"
                >
                  {validResolutions.map((res) => (
                    <option key={res} value={res}>
                      {t.dpi(res)}
                    </option>
                  ))}
                </select>
              </div>

              <div className="space-y-1">
                <label htmlFor={paperId} className="block text-xs font-medium">
                  {t.paperSize}
                </label>
                <select
                  id={paperId}
                  disabled={busy}
                  value={paperSize}
                  onChange={(e) => setPaperSize(e.target.value as ScanPaperSize)}
                  className="h-9 w-full rounded-md border border-input bg-background px-2 text-xs disabled:opacity-50"
                >
                  {PAPER_SIZES.map((p) => (
                    <option key={p} value={p}>
                      {t.papers[p]}
                    </option>
                  ))}
                </select>
              </div>
            </div>
          )}

          {/* Scan / Cancel scan action bar */}
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div className="flex items-center gap-2">
              <Button type="button" disabled={!canScan} onClick={handleStartScan}>
                {scanButtonLabel}
              </Button>
              {scanning && (
                <Button type="button" variant="outline" onClick={handleCancelScan}>
                  {t.cancelScan}
                </Button>
              )}
            </div>
            <span className="text-xs text-muted-foreground">
              {isInsert ? t.insertLimitsNote(LIMITS.maxScanPages) : t.limitsNote(LIMITS.maxScanPages)}
            </span>
          </div>

          {/* Progress & error announcements */}
          {(progressText || creating) && (
            <p role="status" aria-live="polite" className="text-sm font-medium">
              {creating ? (isInsert ? t.inserting : t.creating) : progressText}
            </p>
          )}
          {errorText && (
            <p role="alert" aria-live="assertive" className="text-sm text-destructive">
              {errorText}
            </p>
          )}

          {/* Scanned page thumbnails */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <h3 className="font-medium">{t.pagesTitle(pages.length)}</h3>
              {pages.length > 0 && (
                <span className="text-xs text-muted-foreground">{t.reorderHint}</span>
              )}
            </div>
            {pages.length === 0 ? (
              <p className="rounded-md border border-dashed px-4 py-6 text-center text-xs text-muted-foreground">
                {t.pagesEmpty}
              </p>
            ) : (
              <ul
                aria-label={t.pagesListLabel}
                className="grid grid-cols-2 gap-2 sm:grid-cols-3"
              >
                {pages.map((page, index) => {
                  const deg = rotationDegrees(page.rotation);
                  const n = index + 1;
                  return (
                    <li
                      key={page.id}
                      ref={(el) => {
                        if (el) rowRefs.current.set(page.id, el);
                        else rowRefs.current.delete(page.id);
                      }}
                      tabIndex={0}
                      onKeyDown={(e) => handleRowKeyDown(index, e)}
                      className="flex flex-col items-center gap-1.5 rounded-md border bg-muted/20 p-2 outline-none focus-visible:ring-2 focus-visible:ring-ring"
                    >
                      <div className="flex h-32 w-full items-center justify-center overflow-hidden rounded bg-background">
                        <img
                          src={page.thumbnailUrl}
                          alt={t.pageAlt(n)}
                          style={{ transform: `rotate(${deg}deg)` }}
                          className="max-h-full max-w-full object-contain transition-transform"
                        />
                      </div>
                      <span className="text-xs font-medium">{t.pageNumber(n)}</span>
                      <div className="flex items-center gap-0.5">
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          disabled={busy}
                          aria-label={t.rotateLeft(n)}
                          onClick={() => handleRotate(index, "cw270")}
                        >
                          <RotateCcw className="size-3.5" aria-hidden="true" />
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          disabled={busy}
                          aria-label={t.rotateRight(n)}
                          onClick={() => handleRotate(index, "cw90")}
                        >
                          <RotateCw className="size-3.5" aria-hidden="true" />
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          disabled={busy || index === 0}
                          aria-label={t.moveUp(n)}
                          onClick={() => handleMove(index, index - 1)}
                        >
                          <ArrowUp className="size-3.5" aria-hidden="true" />
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          disabled={busy || index === pages.length - 1}
                          aria-label={t.moveDown(n)}
                          onClick={() => handleMove(index, index + 1)}
                        >
                          <ArrowDown className="size-3.5" aria-hidden="true" />
                        </Button>
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon"
                          className="size-7"
                          disabled={busy}
                          aria-label={t.removePage(n)}
                          onClick={() => handleRemove(index)}
                        >
                          <Trash2 className="size-3.5" aria-hidden="true" />
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>

          <div className="sr-only" role="status" aria-live="polite">
            {announcement}
          </div>
        </div>

        <DialogFooter>
          <Button type="button" variant="outline" disabled={creating} onClick={handleClose}>
            {t.cancel}
          </Button>
          <Button type="button" disabled={!canCreate} onClick={handleCommit}>
            {isInsert ? t.insert : t.createPdf}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
