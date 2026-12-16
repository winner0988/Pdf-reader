// Pure helpers for scanner capability filtering and scanned page list manipulation
// (B7-07, #689, ADR 0031).

import {
  LIMITS,
  type Rotation,
  type ScanColorMode,
  type ScanPaperSize,
  type ScanSourceCaps,
} from "@/ipc/generated/contract";

const MAX_PIXELS = 64_000_000;
const MAX_SIDE_PX = 65_535;

/** Physical paper size in inches `[width, height]`. Mirrors `ScanPaperSize::inches` in Rust. */
export function paperSizeInches(
  paperSize: ScanPaperSize,
  maxWidthMilliIn: number | null,
  maxHeightMilliIn: number | null,
): [number, number] {
  switch (paperSize) {
    case "a4":
      return [210 / 25.4, 297 / 25.4];
    case "letter":
      return [8.5, 11];
    case "legal":
      return [8.5, 14];
    case "max":
      if (maxWidthMilliIn && maxHeightMilliIn && maxWidthMilliIn > 0 && maxHeightMilliIn > 0) {
        return [maxWidthMilliIn / 1000, maxHeightMilliIn / 1000];
      }
      return [210 / 25.4, 297 / 25.4];
  }
}

/**
 * Returns whether `(dpi, colorMode, paperSize)` fits within the 64 MiB per-page limit and
 * 64-megapixel ceiling (ADR 0031, POC #758). Devices that only support uncompressed BMP/TIFF
 * (`!supportsCompressed`) exclude combinations like 600 dpi color A4 (~99.6 MiB).
 */
export function scanCombinationFitsLimit(
  dpi: number,
  colorMode: ScanColorMode,
  paperSize: ScanPaperSize,
  supportsCompressed: boolean,
  maxWidthMilliIn: number | null,
  maxHeightMilliIn: number | null,
): boolean {
  if (dpi < LIMITS.minScanDpi || dpi > LIMITS.maxScanDpi) return false;
  const [wIn, hIn] = paperSizeInches(paperSize, maxWidthMilliIn, maxHeightMilliIn);
  const widthPx = Math.ceil(wIn * dpi);
  const heightPx = Math.ceil(hIn * dpi);
  if (widthPx <= 0 || heightPx <= 0 || widthPx > MAX_SIDE_PX || heightPx > MAX_SIDE_PX) {
    return false;
  }
  if (widthPx * heightPx > MAX_PIXELS) return false;
  if (supportsCompressed) return true;

  const bpp = colorMode === "color" ? 24 : 8;
  const stride = Math.floor((widthPx * bpp + 31) / 32) * 4;
  const bmpBytes = stride * heightPx + 1078;
  return bmpBytes <= LIMITS.maxScanPageBytes;
}

/** Filters `source.resolutions` to combinations fitting within the 64 MiB per-page ceiling. */
export function availableResolutions(
  source: ScanSourceCaps,
  colorMode: ScanColorMode,
  paperSize: ScanPaperSize,
): number[] {
  return source.resolutions.filter((dpi) =>
    scanCombinationFitsLimit(
      dpi,
      colorMode,
      paperSize,
      source.supportsCompressed,
      source.maxWidthMilliIn,
      source.maxHeightMilliIn,
    ),
  );
}

/** Picks 300 dpi when offered, otherwise the closest supported resolution. */
export function defaultResolution(resolutions: readonly number[]): number | null {
  if (resolutions.length === 0) return null;
  if (resolutions.includes(300)) return 300;
  let best = resolutions[0]!;
  let bestDiff = Math.abs(best - 300);
  for (const dpi of resolutions) {
    const diff = Math.abs(dpi - 300);
    if (diff < bestDiff) {
      best = dpi;
      bestDiff = diff;
    }
  }
  return best;
}

/** Converts worker-rendered PNG thumbnail bytes to a `data:image/png;base64,...` URL. */
export function pngBytesToDataUrl(bytes: readonly number[]): string {
  const chunkSize = 0x8000;
  const parts: string[] = [];
  for (let i = 0; i < bytes.length; i += chunkSize) {
    parts.push(String.fromCharCode(...bytes.slice(i, i + chunkSize)));
  }
  return `data:image/png;base64,${btoa(parts.join(""))}`;
}

/** Converts a `Rotation` union to CSS degrees (`0 | 90 | 180 | 270`). */
export function rotationDegrees(rotation: Rotation): 0 | 90 | 180 | 270 {
  switch (rotation) {
    case "cw90":
      return 90;
    case "cw180":
      return 180;
    case "cw270":
      return 270;
    default:
      return 0;
  }
}

/** Moves an element in an immutable array copy. */
export function moveItem<T>(list: readonly T[], from: number, to: number): T[] {
  if (from === to || from < 0 || to < 0 || from >= list.length || to >= list.length) {
    return [...list];
  }
  const next = [...list];
  const [item] = next.splice(from, 1);
  next.splice(to, 0, item!);
  return next;
}
