// The pen and the stamps (B2-08, docs/architecture/annotations.md): what the user can choose,
// and the geometry of drawing, placing, moving and resizing. Pure, so that it is tested without
// a page.

import type { PageSize, Rotation } from "@/features/shell/model";
import { boxToPage, type PageBox } from "@/features/viewer/layout";
import {
  LIMITS,
  type InkColor,
  type InkWidth,
  type Point,
  type Rect,
  type StampImageInfo,
  type StampName,
  type SymbolKind,
} from "@/ipc/generated/contract";

export type ShapeToolKind = "rectangle" | "ellipse" | "line" | "arrow" | "polygon" | "polyLine";

/**
 * What the pointer does on the pages: draws with the pen, or places a stamp (one of the standard
 * ones, or a picture of the user's own), or draws a shape (rectangle, ellipse, line, arrow,
 * polygon, or polyline).
 */
export type Tool =
  | { kind: "pen"; color: InkColor; width: InkWidth }
  | { kind: "stamp"; stamp: StampName }
  | { kind: "symbol"; symbol: SymbolKind; color: InkColor }
  | { kind: "picture"; picture: StampImageInfo }
  | { kind: "textBox" }
  | { kind: "redaction" }
  | { kind: "link" }
  | { kind: "shape"; shapeKind: ShapeToolKind; color: InkColor; width: InkWidth; cloudy: boolean };

export const INK_COLORS: InkColor[] = ["black", "red", "blue", "green"];
export const INK_WIDTHS: InkWidth[] = ["thin", "medium", "thick"];
export const STAMPS: StampName[] = [
  "approved",
  "notApproved",
  "draft",
  "final",
  "confidential",
  "forComment",
  "asIs",
  "topSecret",
];
export const SYMBOLS: SymbolKind[] = ["check", "cross", "dot"];

/** The pen colors as the worker draws them (docs/architecture/annotations.md). */
export const INK_SWATCH: Record<InkColor, string> = {
  black: "rgb(0 0 0)",
  red: "rgb(217 26 26)",
  blue: "rgb(26 77 217)",
  green: "rgb(26 153 51)",
};

/** How thick each pen width is, in points. */
export const INK_WIDTH_PT: Record<InkWidth, number> = { thin: 1, medium: 2.5, thick: 5 };

/** A stamp is put down 150 points wide, in the shape MuPDF draws them (190 : 50). */
export const STAMP_WIDTH_PT = 150;
export const STAMP_HEIGHT_PT = (STAMP_WIDTH_PT * 50) / 190;

/** The least a pen's points are apart on the page, in points: closer ones add nothing. */
export const MIN_POINT_DISTANCE_PT = 1;

/**
 * `points` thinned: the first is kept, then every one at least `distance` from the one kept
 * before it, and the last, so that the stroke ends where the pen did.
 */
export function thin(points: readonly Point[], distance: number): Point[] {
  const kept: Point[] = [];
  for (const point of points) {
    const last = kept.at(-1);
    if (!last || Math.hypot(point.x - last.x, point.y - last.y) >= distance) kept.push(point);
  }
  // The stroke ends where the pen did, unless that is where the last kept point is already.
  const end = points.at(-1);
  const last = kept.at(-1);
  if (end && last && (end.x !== last.x || end.y !== last.y)) kept.push(end);
  return kept;
}

/**
 * The points of a stroke as the main process takes them: thinned, and not more than a drawing may
 * have, in hundredths of a point (more digits say nothing and only make the edit longer).
 */
export function strokePoints(points: readonly Point[]): Point[] {
  const hundredths = (value: number) => Math.round(value * 100) / 100;
  let distance = MIN_POINT_DISTANCE_PT;
  let kept = thin(points, distance);
  while (kept.length > LIMITS.maxInkPoints) {
    distance *= 2;
    kept = thin(points, distance);
  }
  return kept.map((point) => ({ x: hundredths(point.x), y: hundredths(point.y) }));
}

/** `point` (page space) as it is, or on the page's edge nearest to it when the pointer left the page. */
export function keptPointOnPage(point: Point, page: PageSize): Point {
  return { x: Math.min(Math.max(point.x, 0), page.widthPt), y: Math.min(Math.max(point.y, 0), page.heightPt) };
}

/** A rectangle of the given size around `at` (page space), moved to lie inside the page. */
function rectAround(at: Point, page: PageSize, width: number, height: number): Rect {
  const place = (center: number, size: number, limit: number): [number, number] => {
    const start = Math.min(Math.max(center - size / 2, 0), Math.max(limit - size, 0));
    return [start, start + size];
  };
  const [x0, x1] = place(at.x, width, page.widthPt);
  const [y0, y1] = place(at.y, height, page.heightPt);
  return { x0, y0, x1, y1 };
}

/** The rectangle a stamp takes when put down at `at` (page space), inside the page. */
export function stampRectAt(at: Point, page: PageSize): Rect {
  return rectAround(at, page, STAMP_WIDTH_PT, STAMP_HEIGHT_PT);
}

/** A fill-and-sign symbol is put down 16 × 16 points by default (B9-01, #901). */
export const SYMBOL_SIZE_PT = 16;

/** The rectangle a fill-and-sign symbol takes when put down at `at` (page space), inside the page. */
export function symbolRectAt(at: Point, page: PageSize): Rect {
  return rectAround(at, page, Math.min(SYMBOL_SIZE_PT, page.widthPt), Math.min(SYMBOL_SIZE_PT, page.heightPt));
}

/** A text box is put down 240 points wide and 48 high; it is resized afterwards. */
export const TEXT_BOX_WIDTH_PT = 240;
export const TEXT_BOX_HEIGHT_PT = 48;

/** The rectangle a text box takes when put down at `at` (page space), inside the page. */
export function textBoxRectAt(at: Point, page: PageSize): Rect {
  return rectAround(at, page, Math.min(TEXT_BOX_WIDTH_PT, page.widthPt), Math.min(TEXT_BOX_HEIGHT_PT, page.heightPt));
}

/** A default redaction box is put down 140 points wide and 24 high. */
export const REDACTION_WIDTH_PT = 140;
export const REDACTION_HEIGHT_PT = 24;

/** The rectangle a redaction mark takes when put down at `at` (page space), inside the page. */
export function redactionRectAt(at: Point, page: PageSize): Rect {
  return rectAround(at, page, Math.min(REDACTION_WIDTH_PT, page.widthPt), Math.min(REDACTION_HEIGHT_PT, page.heightPt));
}

/** A default link is put down 120 points wide and 24 high. */
export const LINK_WIDTH_PT = 120;
export const LINK_HEIGHT_PT = 24;

/** The rectangle a link takes when put down at `at` (page space), inside the page. */
export function linkRectAt(at: Point, page: PageSize): Rect {
  return rectAround(at, page, Math.min(LINK_WIDTH_PT, page.widthPt), Math.min(LINK_HEIGHT_PT, page.heightPt));
}

/** The longer side of a picture stamp when it is put down, in points. */
export const PICTURE_LONG_SIDE_PT = 150;

/**
 * The rectangle a picture stamp takes when put down at `at`: the picture's own shape with its
 * longer side `PICTURE_LONG_SIDE_PT`, inside the page. A very long and thin picture gets the
 * least side a stamp may have on its shorter side (a little out of shape, but it can be grabbed).
 */
export function pictureRectAt(at: Point, page: PageSize, picture: Pick<StampImageInfo, "width" | "height">): Rect {
  const scale = PICTURE_LONG_SIDE_PT / Math.max(picture.width, picture.height, 1);
  const least = LIMITS.minAnnotationSidePt;
  return rectAround(
    at,
    page,
    Math.max(picture.width * scale, least),
    Math.max(picture.height * scale, least),
  );
}

/** A box on a page as the screen shows it, in CSS pixels from the page's top left. */
export type Box = { left: number; top: number; width: number; height: number };

/** The places on a box that can be dragged: its corners and the middles of its sides. */
export type Handle = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

export const HANDLES: Handle[] = ["nw", "n", "ne", "e", "se", "s", "sw", "w"];

/** The corners of a box: the ones a stamp is resized by (it keeps its shape). */
export const isCorner = (handle: Handle) => handle.length === 2;

/** `box` moved by `dx` and `dy`. */
export function moved(box: Box, dx: number, dy: number): Box {
  return { ...box, left: box.left + dx, top: box.top + dy };
}

/**
 * `box` with the side or corner `handle` dragged by `dx` and `dy`, never less than `min` wide or
 * high. With `keepShape` (a corner of a stamp) the box keeps its shape, and the opposite corner
 * stays where it is.
 */
export function dragged(box: Box, handle: Handle, dx: number, dy: number, min: number, keepShape: boolean): Box {
  const west = handle.includes("w");
  const east = handle.includes("e");
  const north = handle.includes("n");
  const south = handle.includes("s");
  if (keepShape && isCorner(handle)) {
    // How far the corner went from the opposite one, as a fraction of each side.
    const along = (east ? dx : -dx) / box.width;
    const down = (south ? dy : -dy) / box.height;
    const change = Math.abs(along) >= Math.abs(down) ? along : down;
    const scale = Math.max(1 + change, min / Math.min(box.width, box.height));
    const width = box.width * scale;
    const height = box.height * scale;
    return {
      left: west ? box.left + box.width - width : box.left,
      top: north ? box.top + box.height - height : box.top,
      width,
      height,
    };
  }
  let left = box.left;
  let right = box.left + box.width;
  let top = box.top;
  let bottom = box.top + box.height;
  if (west) left = Math.min(left + dx, right - min);
  if (east) right = Math.max(right + dx, left + min);
  if (north) top = Math.min(top + dy, bottom - min);
  if (south) bottom = Math.max(bottom + dy, top + min);
  return { left, top, width: right - left, height: bottom - top };
}

/** The rectangle (page space) of a box on a page as the screen shows it, whatever its rotation. */
export function rectOfBox(box: Box, page: PageSize, rotation: Rotation, size: PageBox): Rect {
  const a = boxToPage({ x: box.left, y: box.top }, page, rotation, size);
  const b = boxToPage({ x: box.left + box.width, y: box.top + box.height }, page, rotation, size);
  return { x0: Math.min(a.x, b.x), y0: Math.min(a.y, b.y), x1: Math.max(a.x, b.x), y1: Math.max(a.y, b.y) };
}

/** `rect` (page space) moved, if it can be, so that it lies inside `page`; as it was if it is larger. */
export function keptOnPage(rect: Rect, page: PageSize): Rect {
  const shift = (from: number, to: number, limit: number) => {
    if (to - from > limit) return 0;
    if (from < 0) return -from;
    if (to > limit) return limit - to;
    return 0;
  };
  const dx = shift(rect.x0, rect.x1, page.widthPt);
  const dy = shift(rect.y0, rect.y1, page.heightPt);
  return { x0: rect.x0 + dx, y0: rect.y0 + dy, x1: rect.x1 + dx, y1: rect.y1 + dy };
}

/**
 * A line from `from` to `to` (page space) moved as a whole, keeping its shape and length, so that
 * both endpoints lie inside `page` (like `keptOnPage` for rectangles).
 */
export function keepLineOnPage(from: Point, to: Point, page: PageSize): { from: Point; to: Point } {
  const rect: Rect = {
    x0: Math.min(from.x, to.x),
    y0: Math.min(from.y, to.y),
    x1: Math.max(from.x, to.x),
    y1: Math.max(from.y, to.y),
  };
  const kept = keptOnPage(rect, page);
  const dx = kept.x0 - rect.x0;
  const dy = kept.y0 - rect.y0;
  return {
    from: { x: from.x + dx, y: from.y + dy },
    to: { x: to.x + dx, y: to.y + dy },
  };
}

/**
 * Calculates a rectangular area from start to current point, enforcing a 1:1 square ratio
 * if shiftKey is true.
 */
export function shapeRect(start: Point, current: Point, shiftKey: boolean): Rect {
  let curX = current.x;
  let curY = current.y;
  if (shiftKey) {
    const side = Math.max(Math.abs(curX - start.x), Math.abs(curY - start.y));
    curX = start.x + (curX >= start.x ? side : -side);
    curY = start.y + (curY >= start.y ? side : -side);
  }
  return {
    x0: Math.min(start.x, curX),
    y0: Math.min(start.y, curY),
    x1: Math.max(start.x, curX),
    y1: Math.max(start.y, curY),
  };
}

/**
 * Calculates line endpoints from start to current point, snapping to the nearest 45° angle
 * (horizontal, vertical, diagonal) if shiftKey is true.
 */
export function shapeLine(start: Point, current: Point, shiftKey: boolean): { from: Point; to: Point } {
  let to = { ...current };
  if (shiftKey) {
    const dx = current.x - start.x;
    const dy = current.y - start.y;
    const dist = Math.hypot(dx, dy);
    if (dist > 0) {
      const angle = Math.atan2(dy, dx);
      const snapped = Math.round(angle / (Math.PI / 4)) * (Math.PI / 4);
      to = {
        x: Math.round((start.x + dist * Math.cos(snapped)) * 100) / 100,
        y: Math.round((start.y + dist * Math.sin(snapped)) * 100) / 100,
      };
    }
  }
  return { from: start, to };
}

/** Whether `kind` supports cloudy borders in our UI and MuPDF worker (Rectangle and Polygon only). */
export function shapeSupportsCloudy(kind: ShapeToolKind | string): boolean {
  return kind === "rectangle" || kind === "polygon";
}

/** Snaps a segment ending at `current` to the nearest multiple of 45° relative to `anchor`. */
export function snapSegmentAngle(anchor: Point, current: Point): Point {
  return shapeLine(anchor, current, true).to;
}

/** Computes the axis-aligned bounding box of `vertices` (returns zero rect when empty). */
export function boundingBoxOfVertices(vertices: readonly Point[]): Rect {
  if (vertices.length === 0) return { x0: 0, y0: 0, x1: 0, y1: 0 };
  let x0 = Infinity;
  let y0 = Infinity;
  let x1 = -Infinity;
  let y1 = -Infinity;
  for (const p of vertices) {
    if (p.x < x0) x0 = p.x;
    if (p.y < y0) y0 = p.y;
    if (p.x > x1) x1 = p.x;
    if (p.y > y1) y1 = p.y;
  }
  return { x0, y0, x1, y1 };
}

/**
 * Adjusts a proposed translation `(dx, dy)` of `vertices` so that every vertex stays inside
 * `page` bounds `[0..widthPt, 0..heightPt]`.
 */
export function keepVerticesOnPage(
  vertices: readonly Point[],
  dx: number,
  dy: number,
  page: PageSize,
): { dx: number; dy: number } {
  if (vertices.length === 0) return { dx: 0, dy: 0 };
  const bounds = boundingBoxOfVertices(vertices);
  const movedBounds: Rect = {
    x0: bounds.x0 + dx,
    y0: bounds.y0 + dy,
    x1: bounds.x1 + dx,
    y1: bounds.y1 + dy,
  };
  const kept = keptOnPage(movedBounds, page);
  return {
    dx: kept.x0 - bounds.x0,
    dy: kept.y0 - bounds.y0,
  };
}

/** Translates every vertex in `vertices` by `(dx, dy)`. */
export function translateVertices(vertices: readonly Point[], dx: number, dy: number): Point[] {
  return vertices.map((p) => ({ x: p.x + dx, y: p.y + dy }));
}

/**
 * Builds a valid `SetAnnotationRect` payload for translating a polygon or polyline by `(dx, dy)`.
 * Worker computes translation delta from `(rect.x0 - oldBounds.x0, rect.y0 - oldBounds.y0)`; padding
 * `x1`/`y1` ensures flat horizontal/vertical polylines satisfy `LIMITS.minAnnotationSidePt`.
 */
export function polygonMoveRect(oldRect: Rect, dx: number, dy: number): Rect {
  const x0 = oldRect.x0 + dx;
  const y0 = oldRect.y0 + dy;
  return {
    x0,
    y0,
    x1: Math.max(oldRect.x1 + dx, x0 + LIMITS.minAnnotationSidePt),
    y1: Math.max(oldRect.y1 + dy, y0 + LIMITS.minAnnotationSidePt),
  };
}
