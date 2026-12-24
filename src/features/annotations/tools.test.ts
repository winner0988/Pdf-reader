import { describe, expect, it } from "vitest";

import {
  dragged,
  keepLineOnPage,
  keptOnPage,
  keptPointOnPage,
  moved,
  PICTURE_LONG_SIDE_PT,
  pictureRectAt,
  rectOfBox,
  STAMP_HEIGHT_PT,
  STAMP_WIDTH_PT,
  stampRectAt,
  strokePoints,
  SYMBOL_SIZE_PT,
  symbolRectAt,
  TEXT_BOX_HEIGHT_PT,
  TEXT_BOX_WIDTH_PT,
  textBoxRectAt,
  thin,
  shapeLine,
  shapeRect,
  snapSegmentAngle,
  keepVerticesOnPage,
  translateVertices,
} from "@/features/annotations/tools";
import type { Rotation } from "@/features/shell/model";
import { displayedSize, rectToBox } from "@/features/viewer/layout";
import { LIMITS } from "@/ipc/generated/contract";

const LETTER = { widthPt: 612, heightPt: 792 };

describe("a stroke of the pen", () => {
  it("keeps the first point, the points a little apart, and the last", () => {
    const points = [0, 0.2, 0.4, 1.1, 1.3, 2.4, 2.5].map((x) => ({ x, y: 0 }));
    expect(thin(points, 1).map((point) => point.x)).toEqual([0, 1.1, 2.4, 2.5]);
    // A dot stays a point; a click that moved a hair is a tiny line.
    expect(thin([{ x: 5, y: 5 }], 1)).toEqual([{ x: 5, y: 5 }]);
    expect(thin([{ x: 5, y: 5 }, { x: 5.2, y: 5 }], 1)).toHaveLength(2);
    expect(thin([], 1)).toEqual([]);
  });

  it("never has more points than a drawing may", () => {
    const long = Array.from({ length: LIMITS.maxInkPoints * 3 }, (_, index) => ({ x: index * 1.1, y: 0 }));
    const kept = strokePoints(long);
    expect(kept.length).toBeLessThanOrEqual(LIMITS.maxInkPoints);
    expect(kept[0]).toEqual(long[0]);
    expect(kept.at(-1)!.x).toBeCloseTo(long.at(-1)!.x, 1);
  });

  it("says its points in hundredths of a point", () => {
    expect(strokePoints([{ x: 1.23456, y: 2.00001 }, { x: 10.006, y: 20 }])).toEqual([
      { x: 1.23, y: 2 },
      { x: 10.01, y: 20 },
    ]);
  });
});

describe("placing a stamp", () => {
  it("centers it where the pointer is, in its own shape", () => {
    const rect = stampRectAt({ x: 300, y: 400 }, LETTER);
    expect(rect.x1 - rect.x0).toBeCloseTo(STAMP_WIDTH_PT);
    expect(rect.y1 - rect.y0).toBeCloseTo(STAMP_HEIGHT_PT);
    expect((rect.x0 + rect.x1) / 2).toBeCloseTo(300);
    expect((rect.y0 + rect.y1) / 2).toBeCloseTo(400);
  });

  it("keeps it on the page near an edge, and on a page smaller than it", () => {
    expect(stampRectAt({ x: 5, y: 5 }, LETTER)).toMatchObject({ x0: 0, y0: 0 });
    const far = stampRectAt({ x: 700, y: 900 }, LETTER);
    expect(far.x1).toBeCloseTo(612);
    expect(far.y1).toBeCloseTo(792);
    expect(stampRectAt({ x: 40, y: 20 }, { widthPt: 100, heightPt: 20 })).toMatchObject({ x0: 0, y0: 0 });
  });
});

describe("placing a picture stamp", () => {
  it("takes the shape of the picture, its longer side as long as a stamp's", () => {
    const wide = pictureRectAt({ x: 300, y: 400 }, LETTER, { width: 64, height: 32 });
    expect(wide.x1 - wide.x0).toBeCloseTo(PICTURE_LONG_SIDE_PT);
    expect(wide.y1 - wide.y0).toBeCloseTo(PICTURE_LONG_SIDE_PT / 2);
    expect((wide.x0 + wide.x1) / 2).toBeCloseTo(300);
    expect((wide.y0 + wide.y1) / 2).toBeCloseTo(400);
    const tall = pictureRectAt({ x: 300, y: 400 }, LETTER, { width: 100, height: 400 });
    expect(tall.y1 - tall.y0).toBeCloseTo(PICTURE_LONG_SIDE_PT);
    expect(tall.x1 - tall.x0).toBeCloseTo(PICTURE_LONG_SIDE_PT / 4);
  });

  it("is a little thicker than the picture when it is too thin to grab, and stays on the page", () => {
    const thin = pictureRectAt({ x: 5, y: 790 }, LETTER, { width: 1_000, height: 4 });
    expect(thin.y1 - thin.y0).toBeCloseTo(LIMITS.minAnnotationSidePt);
    expect(thin.x0).toBe(0);
    expect(thin.y1).toBe(792);
  });
});

describe("moving and resizing a box", () => {
  const box = { left: 100, top: 100, width: 200, height: 100 };

  it("moves as far as the pointer", () => {
    expect(moved(box, 10, -5)).toEqual({ left: 110, top: 95, width: 200, height: 100 });
  });

  it("drags a side or a corner, and never below the least size", () => {
    expect(dragged(box, "e", 50, 99, 8, false)).toEqual({ left: 100, top: 100, width: 250, height: 100 });
    expect(dragged(box, "nw", 20, 30, 8, false)).toEqual({ left: 120, top: 130, width: 180, height: 70 });
    expect(dragged(box, "s", 0, -500, 8, false)).toEqual({ left: 100, top: 100, width: 200, height: 8 });
    expect(dragged(box, "w", 500, 0, 8, false)).toEqual({ left: 292, top: 100, width: 8, height: 100 });
  });

  it("keeps the shape of a stamp by its corners, with the opposite corner fixed", () => {
    const grown = dragged(box, "se", 100, 5, 8, true);
    expect(grown.left).toBe(100);
    expect(grown.top).toBe(100);
    expect(grown.width / grown.height).toBeCloseTo(2);
    expect(grown.width).toBeCloseTo(300);
    const shrunk = dragged(box, "nw", 50, 0, 8, true);
    expect(shrunk.left + shrunk.width).toBeCloseTo(300);
    expect(shrunk.top + shrunk.height).toBeCloseTo(200);
    expect(shrunk.width / shrunk.height).toBeCloseTo(2);
    const tiny = dragged(box, "se", -1000, -1000, 8, true);
    expect(Math.min(tiny.width, tiny.height)).toBeCloseTo(8);
  });
});

describe("the rectangle of a box on the screen", () => {
  it("is where the box was taken from, however the page is turned", () => {
    const rect = { x0: 100, y0: 200, x1: 250, y1: 240 };
    for (const rotation of [0, 90, 180, 270] as Rotation[]) {
      const shown = displayedSize(LETTER, rotation);
      const size = { top: 0, width: shown.widthPt * 1.5, height: shown.heightPt * 1.5 };
      const box = rectToBox(rect, LETTER, rotation, size);
      // A quarter turn swaps the sides of what the screen shows.
      expect(box.width).toBeCloseTo(rotation % 180 === 0 ? 225 : 60);
      const back = rectOfBox(box, LETTER, rotation, size);
      expect(back.x0).toBeCloseTo(rect.x0);
      expect(back.y0).toBeCloseTo(rect.y0);
      expect(back.x1).toBeCloseTo(rect.x1);
      expect(back.y1).toBeCloseTo(rect.y1);
    }
  });
});

describe("keeping a point on its page", () => {
  it("leaves one on the page alone and puts one outside on the nearest edge", () => {
    expect(keptPointOnPage({ x: 10, y: 20 }, LETTER)).toEqual({ x: 10, y: 20 });
    expect(keptPointOnPage({ x: -5, y: 900 }, LETTER)).toEqual({ x: 0, y: 792 });
    expect(keptPointOnPage({ x: 700, y: -1 }, LETTER)).toEqual({ x: 612, y: 0 });
  });
});

describe("keeping a rectangle on its page", () => {
  it("shifts it back in, and leaves one larger than the page alone", () => {
    expect(keptOnPage({ x0: -10, y0: 780, x1: 90, y1: 820 }, LETTER)).toEqual({ x0: 0, y0: 752, x1: 100, y1: 792 });
    expect(keptOnPage({ x0: 10, y0: 10, x1: 20, y1: 20 }, LETTER)).toEqual({ x0: 10, y0: 10, x1: 20, y1: 20 });
    expect(keptOnPage({ x0: -5, y0: 0, x1: 700, y1: 10 }, LETTER)).toEqual({ x0: -5, y0: 0, x1: 700, y1: 10 });
  });
});

describe("keeping a line on its page", () => {
  it("shifts both endpoints back in, keeping length and shape, and leaves one larger than the page alone", () => {
    expect(keepLineOnPage({ x: -10, y: 10 }, { x: 50, y: 50 }, LETTER)).toEqual({
      from: { x: 0, y: 10 },
      to: { x: 60, y: 50 },
    });
    expect(keepLineOnPage({ x: 500, y: 700 }, { x: 622, y: 802 }, LETTER)).toEqual({
      from: { x: 490, y: 690 },
      to: { x: 612, y: 792 },
    });
    expect(keepLineOnPage({ x: 10, y: 10 }, { x: 20, y: 20 }, LETTER)).toEqual({
      from: { x: 10, y: 10 },
      to: { x: 20, y: 20 },
    });
  });
});

describe("putting a text box down", () => {
  it("makes a box of the usual size around the point, inside the page", () => {
    const rect = textBoxRectAt({ x: 300, y: 400 }, LETTER);
    expect([rect.x1 - rect.x0, rect.y1 - rect.y0]).toEqual([TEXT_BOX_WIDTH_PT, TEXT_BOX_HEIGHT_PT]);
    expect([(rect.x0 + rect.x1) / 2, (rect.y0 + rect.y1) / 2]).toEqual([300, 400]);
    // At a corner it is moved onto the page, not shrunk.
    expect(textBoxRectAt({ x: 0, y: 0 }, LETTER)).toEqual({ x0: 0, y0: 0, x1: TEXT_BOX_WIDTH_PT, y1: TEXT_BOX_HEIGHT_PT });
    const far = textBoxRectAt({ x: 612, y: 792 }, LETTER);
    expect([far.x1, far.y1]).toEqual([612, 792]);
    expect(far.x1 - far.x0).toBe(TEXT_BOX_WIDTH_PT);
  });

  it("is no larger than a small page, and no smaller than a box can be", () => {
    const small = textBoxRectAt({ x: 50, y: 50 }, { widthPt: 100, heightPt: 30 });
    expect(small.y1 - small.y0).toBe(30);
    expect(TEXT_BOX_HEIGHT_PT).toBeGreaterThanOrEqual(LIMITS.minAnnotationSidePt);
  });
});

describe("shape geometry", () => {
  it("creates rectangle and ellipse bounds with normalized coordinates", () => {
    const r1 = shapeRect({ x: 100, y: 150 }, { x: 50, y: 80 }, false);
    expect(r1).toEqual({
      x0: 50,
      y0: 80,
      x1: 100,
      y1: 150,
    });

    const r2 = shapeRect({ x: 50, y: 50 }, { x: 100, y: 150 }, true);
    // With Shift, square aspect ratio: size = max(50, 100) = 100
    expect(r2).toEqual({
      x0: 50,
      y0: 50,
      x1: 150,
      y1: 150,
    });
  });

  it("creates line and arrow shapes, snapping to 45 degree angles with Shift", () => {
    const l1 = shapeLine({ x: 10, y: 10 }, { x: 100, y: 20 }, false);
    expect(l1).toEqual({
      from: { x: 10, y: 10 },
      to: { x: 100, y: 20 },
    });

    const l2 = shapeLine({ x: 10, y: 10 }, { x: 100, y: 90 }, true);
    expect(l2.to.x - l2.from.x).toBeCloseTo(l2.to.y - l2.from.y);

    const l3 = shapeLine({ x: 10, y: 10 }, { x: 100, y: 20 }, true);
    expect(l3.to.x).toBeGreaterThan(90);
    expect(l3.to.y).toBeCloseTo(10);
  });

  it("snaps polygon and polyline segments to 45 degree angles with Shift and translates vertices within page bounds", () => {
    const snappedDiag = snapSegmentAngle({ x: 100, y: 100 }, { x: 180, y: 170 });
    expect(snappedDiag.x - 100).toBeCloseTo(snappedDiag.y - 100, 1);

    const snappedVert = snapSegmentAngle({ x: 100, y: 100 }, { x: 105, y: 200 });
    expect(snappedVert.x).toBeCloseTo(100, 1);
    expect(snappedVert.y).toBeCloseTo(200, 0);

    const pts = [
      { x: 10, y: 20 },
      { x: 100, y: 20 },
      { x: 60, y: 90 },
    ];
    expect(keepVerticesOnPage(pts, -25, 10, LETTER)).toEqual({ dx: -10, dy: 10 });
    expect(keepVerticesOnPage(pts, 600, 750, LETTER)).toEqual({ dx: 512, dy: 702 });
    expect(translateVertices(pts, 15, -5)).toEqual([
      { x: 25, y: 15 },
      { x: 115, y: 15 },
      { x: 75, y: 85 },
    ]);
  });
});

describe("placing a fill-and-sign symbol (B9-01)", () => {
  it("centers a 16x16 box where the pointer is, inside the page", () => {
    const rect = symbolRectAt({ x: 300, y: 400 }, LETTER);
    expect(rect.x1 - rect.x0).toBeCloseTo(SYMBOL_SIZE_PT);
    expect(rect.y1 - rect.y0).toBeCloseTo(SYMBOL_SIZE_PT);
    expect((rect.x0 + rect.x1) / 2).toBeCloseTo(300);
    expect((rect.y0 + rect.y1) / 2).toBeCloseTo(400);

    expect(symbolRectAt({ x: 2, y: 2 }, LETTER)).toEqual({ x0: 0, y0: 0, x1: 16, y1: 16 });
    const far = symbolRectAt({ x: 700, y: 900 }, LETTER);
    expect(far).toEqual({ x0: 612 - 16, y0: 792 - 16, x1: 612, y1: 792 });
  });
});
