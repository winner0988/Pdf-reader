import { describe, expect, it } from "vitest";

import {
  calloutAnchorOnRect,
  defaultCalloutForRect,
  keepCalloutMoveOnPage,
  pointNearCallout,
  updateCalloutPoint,
} from "@/features/annotations/callout";
import { annotationAt, annotationLabel } from "@/features/annotations/model";
import type { AnnotationId, CalloutLine, PageAnnotation, Rect } from "@/ipc/generated/contract";

const PAGE = { widthPt: 600, heightPt: 800 };
const BOX: Rect = { x0: 260, y0: 140, x1: 420, y1: 190 };

describe("callout geometry helpers (B7-10)", () => {
  it("builds a default 3-point callout inside the page for boxes anywhere on the page", () => {
    const leftSpace = defaultCalloutForRect(BOX, PAGE);
    expect(leftSpace.arrow).toBe(true);
    expect(leftSpace.points).toHaveLength(3);
    for (const p of leftSpace.points) {
      expect(p.x).toBeGreaterThanOrEqual(0);
      expect(p.x).toBeLessThanOrEqual(PAGE.widthPt);
      expect(p.y).toBeGreaterThanOrEqual(0);
      expect(p.y).toBeLessThanOrEqual(PAGE.heightPt);
    }

    // Box flush with left edge places leader to the right.
    const flushLeft = defaultCalloutForRect({ x0: 0, y0: 100, x1: 120, y1: 150 }, PAGE);
    expect(flushLeft.points[2]!.x).toBe(120);
    expect(flushLeft.points[0]!.x).toBeGreaterThan(120);

    // Box spanning full width places leader below.
    const fullWidth = defaultCalloutForRect({ x0: 10, y0: 100, x1: 590, y1: 150 }, PAGE);
    expect(fullWidth.points[2]!.y).toBe(150);
    expect(fullWidth.points[0]!.y).toBeGreaterThan(150);
  });

  it("snaps anchor to rect perimeter and rejects degenerate updates", () => {
    expect(calloutAnchorOnRect(BOX, { x: 220, y: 175 })).toEqual({ x: 260, y: 175 });
    expect(calloutAnchorOnRect(BOX, { x: 460, y: 165 })).toEqual({ x: 420, y: 165 });
    expect(calloutAnchorOnRect(BOX, { x: 300, y: 100 })).toEqual({ x: 300, y: 140 });
    expect(calloutAnchorOnRect(BOX, { x: 265, y: 165 })).toEqual({ x: 260, y: 165 });

    const callout: CalloutLine = {
      points: [
        { x: 100, y: 220 },
        { x: 220, y: 165 },
        { x: 260, y: 165 },
      ],
      arrow: true,
    };
    const movedTip = updateCalloutPoint(BOX, callout, 0, { x: -50, y: 200 }, PAGE);
    expect(movedTip?.points[0]).toEqual({ x: 0, y: 200 });
    expect(movedTip?.points[1]).toEqual({ x: 220, y: 165 });

    const movedKnee = updateCalloutPoint(BOX, callout, 1, { x: 220, y: 175 }, PAGE);
    expect(movedKnee?.points[1]).toEqual({ x: 220, y: 175 });
    expect(movedKnee?.points[2]).toEqual({ x: 260, y: 175 });

    // Colliding tip onto knee is rejected.
    expect(updateCalloutPoint(BOX, callout, 0, { x: 220, y: 165 }, PAGE)).toBeNull();
  });

  it("clamps whole-callout translation so neither box nor leader leaves the page", () => {
    const callout: CalloutLine = {
      points: [
        { x: 50, y: 220 },
        { x: 220, y: 165 },
        { x: 260, y: 165 },
      ],
      arrow: true,
    };
    // Moving left by -100 is clamped to -50 because tip is at x=50.
    const moved = keepCalloutMoveOnPage(BOX, callout, -100, 0, PAGE);
    expect(moved.x0).toBe(210);
    expect(moved.x1).toBe(370);
  });

  it("hit-tests and labels callout annotations properly", () => {
    const callout: CalloutLine = {
      points: [
        { x: 100, y: 220 },
        { x: 220, y: 165 },
        { x: 260, y: 165 },
      ],
      arrow: true,
    };
    expect(pointNearCallout(callout, { x: 240, y: 167 })).toBe(true);
    expect(pointNearCallout(callout, { x: 500, y: 500 })).toBe(false);

    const annot: PageAnnotation = {
      id: 1 as AnnotationId,
      kind: "textBox",
      rect: BOX,
      color: null,
      text: "重點",
      picture: null,
      lineEnds: null,
      shapeColor: null,
      shapeWidth: null,
      vertices: null,
      shapeCloudy: false,
      callout,
      replies: [],
    };
    expect(annotationLabel(annot)).toBe("圖說：重點");
    expect(annotationAt([annot], { x: 240, y: 165 })?.id).toBe(1);
    expect(annotationAt([annot], { x: 300, y: 160 })?.id).toBe(1);
    expect(annotationAt([annot], { x: 500, y: 500 })).toBeNull();
  });
});
