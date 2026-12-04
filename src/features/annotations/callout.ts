// Pure geometry helpers for FreeText callout annotations (B7-10, #745).

import { keptPointOnPage } from "@/features/annotations/tools";
import type { PageSize } from "@/features/shell/model";
import type { CalloutLine, Point, Rect } from "@/ipc/generated/contract";

const clamp = (value: number, min: number, max: number): number => Math.max(min, Math.min(max, value));
const roundPt = (value: number): number => Math.round(value * 100) / 100;
const roundPoint = (p: Point): Point => ({ x: roundPt(p.x), y: roundPt(p.y) });

function samePoint(a: Point, b: Point): boolean {
  return Math.hypot(a.x - b.x, a.y - b.y) < 1e-3;
}

/**
 * Projects `from` onto the perimeter of `rect`: clamps exterior points to the nearest edge
 * (so a horizontal/vertical segment meets the side cleanly) and projects interior points to
 * the closest side.
 */
export function calloutAnchorOnRect(rect: Rect, from: Point): Point {
  const minX = Math.min(rect.x0, rect.x1);
  const maxX = Math.max(rect.x0, rect.x1);
  const minY = Math.min(rect.y0, rect.y1);
  const maxY = Math.max(rect.y0, rect.y1);
  const cx = clamp(from.x, minX, maxX);
  const cy = clamp(from.y, minY, maxY);
  if (from.x < minX || from.x > maxX || from.y < minY || from.y > maxY) {
    return { x: cx, y: cy };
  }
  const dl = Math.abs(cx - minX);
  const dr = Math.abs(maxX - cx);
  const dt = Math.abs(cy - minY);
  const db = Math.abs(maxY - cy);
  const best = Math.min(dl, dr, dt, db);
  if (best === dl) return { x: minX, y: cy };
  if (best === dr) return { x: maxX, y: cy };
  if (best === dt) return { x: cx, y: minY };
  return { x: cx, y: maxY };
}

/**
 * Builds a default 3-point callout leader line (`[tip, knee, anchor]`, with arrowhead) attached
 * to `rect`, kept completely inside `page`.
 */
export function defaultCalloutForRect(rect: Rect, page: PageSize): CalloutLine {
  const minX = clamp(Math.min(rect.x0, rect.x1), 0, page.widthPt);
  const maxX = clamp(Math.max(rect.x0, rect.x1), 0, page.widthPt);
  const minY = clamp(Math.min(rect.y0, rect.y1), 0, page.heightPt);
  const maxY = clamp(Math.max(rect.y0, rect.y1), 0, page.heightPt);
  const midX = (minX + maxX) / 2;
  const midY = (minY + maxY) / 2;

  let tip: Point;
  let knee: Point;
  let anchor: Point;

  if (minX >= 60) {
    anchor = { x: minX, y: midY };
    knee = { x: Math.max(0, minX - 24), y: midY };
    const tipY = midY + 36 <= page.heightPt ? midY + 36 : Math.max(0, midY - 36);
    tip = { x: Math.max(0, minX - 72), y: tipY };
  } else if (page.widthPt - maxX >= 60) {
    anchor = { x: maxX, y: midY };
    knee = { x: Math.min(page.widthPt, maxX + 24), y: midY };
    const tipY = midY + 36 <= page.heightPt ? midY + 36 : Math.max(0, midY - 36);
    tip = { x: Math.min(page.widthPt, maxX + 72), y: tipY };
  } else if (page.heightPt - maxY >= 40) {
    anchor = { x: midX, y: maxY };
    knee = { x: midX, y: Math.min(page.heightPt, maxY + 16) };
    const tipX = midX - 36 >= 0 ? midX - 36 : Math.min(page.widthPt, midX + 36);
    tip = { x: tipX, y: Math.min(page.heightPt, maxY + 48) };
  } else {
    anchor = { x: midX, y: minY };
    knee = { x: midX, y: Math.max(0, minY - 16) };
    const tipX = midX - 36 >= 0 ? midX - 36 : Math.min(page.widthPt, midX + 36);
    tip = { x: tipX, y: Math.max(0, minY - 48) };
  }

  const pts = [
    keptPointOnPage(tip, page),
    keptPointOnPage(knee, page),
    keptPointOnPage(anchor, page),
  ];
  if (!samePoint(pts[0]!, pts[1]!) && !samePoint(pts[1]!, pts[2]!)) {
    return { points: pts, arrow: true };
  }

  // Fallback for very small pages or boxes touching every edge: a 2-point leader inside the page.
  const fallbackTip = keptPointOnPage(
    {
      x: minX > 4 ? 0 : page.widthPt,
      y: midY,
    },
    page,
  );
  const fallbackAnchor = keptPointOnPage(calloutAnchorOnRect(rect, fallbackTip), page);
  if (!samePoint(fallbackTip, fallbackAnchor)) {
    return { points: [fallbackTip, fallbackAnchor], arrow: true };
  }
  return {
    points: [
      { x: 0, y: 0 },
      { x: Math.min(page.widthPt, 12), y: Math.min(page.heightPt, 12) },
    ],
    arrow: true,
  };
}

/**
 * Updates either the tip (`index === 0`) or knee (`index === 1`) of `callout` to `nextPoint`
 * (clamped onto `page`), re-snapping the anchor onto `rect` when the knee (or 2-point tip) moves.
 * Returns `null` if adjacent points would collapse onto each other.
 */
export function updateCalloutPoint(
  rect: Rect,
  callout: CalloutLine,
  index: number,
  nextPoint: Point,
  page: PageSize,
): CalloutLine | null {
  if (callout.points.length !== 2 && callout.points.length !== 3) return null;
  if (index < 0 || index >= callout.points.length - 1) return null;

  const clamped = roundPoint(keptPointOnPage(nextPoint, page));
  const next = callout.points.map((p, i) => (i === index ? clamped : p));

  if (index === next.length - 2) {
    next[next.length - 1] = roundPoint(keptPointOnPage(calloutAnchorOnRect(rect, clamped), page));
  }

  for (let i = 0; i + 1 < next.length; i++) {
    if (samePoint(next[i]!, next[i + 1]!)) return null;
  }
  return { points: next, arrow: callout.arrow };
}

/**
 * Clamps a translation `(dx, dy)` of a callout text box so that both `rect` and every point of
 * `callout` stay inside `page`.
 */
export function keepCalloutMoveOnPage(
  rect: Rect,
  callout: CalloutLine,
  dx: number,
  dy: number,
  page: PageSize,
): Rect {
  let minX = Math.min(rect.x0, rect.x1);
  let maxX = Math.max(rect.x0, rect.x1);
  let minY = Math.min(rect.y0, rect.y1);
  let maxY = Math.max(rect.y0, rect.y1);
  for (const p of callout.points) {
    minX = Math.min(minX, p.x);
    maxX = Math.max(maxX, p.x);
    minY = Math.min(minY, p.y);
    maxY = Math.max(maxY, p.y);
  }

  const clampedDx =
    maxX - minX <= page.widthPt ? clamp(dx, -minX, page.widthPt - maxX) : 0;
  const clampedDy =
    maxY - minY <= page.heightPt ? clamp(dy, -minY, page.heightPt - maxY) : 0;

  return {
    x0: rect.x0 + clampedDx,
    y0: rect.y0 + clampedDy,
    x1: rect.x1 + clampedDx,
    y1: rect.y1 + clampedDy,
  };
}

function pointToSegmentDistance(point: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lenSq = dx * dx + dy * dy;
  if (lenSq < 1e-9) return Math.hypot(point.x - a.x, point.y - a.y);
  const t = clamp(((point.x - a.x) * dx + (point.y - a.y) * dy) / lenSq, 0, 1);
  return Math.hypot(point.x - (a.x + t * dx), point.y - (a.y + t * dy));
}

/** Whether `point` (page space) lies within `tolerance` points of any segment of `callout`. */
export function pointNearCallout(callout: CalloutLine, point: Point, tolerance = 6): boolean {
  for (let i = 0; i + 1 < callout.points.length; i++) {
    if (pointToSegmentDistance(point, callout.points[i]!, callout.points[i + 1]!) <= tolerance) {
      return true;
    }
  }
  return false;
}
