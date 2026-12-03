// Draggable and keyboard-accessible handles for a FreeText callout's pointer tip and knee point
// (B7-10, #745). Stays mounted while `fresh` is false so keyboard focus never drops between edits.

import { useState, type KeyboardEvent, type PointerEvent } from "react";

import { updateCalloutPoint } from "@/features/annotations/callout";
import type { PageSize, Rotation } from "@/features/shell/model";
import { boxToPage, displayedSize, pageToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type { CalloutLine, PageAnnotation, Point } from "@/ipc/generated/contract";

const t = strings.annotations;

type CalloutHandlesProps = {
  annotation: PageAnnotation;
  callout: CalloutLine;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  /** Whether the annotation list matches the current document; edits wait until fresh. */
  fresh: boolean;
  onCallout: (callout: CalloutLine) => void;
  onRelease: () => void;
};

type Drag = {
  index: number;
  pointer: number;
  startClient: Point;
  origPx: Point;
};

const HANDLE_PX = 12;

const ARROWS: Record<string, [number, number] | undefined> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

function arrowHeadPath(tip: Point, next: Point): string | null {
  const dx = next.x - tip.x;
  const dy = next.y - tip.y;
  const len = Math.hypot(dx, dy);
  if (len < 1e-3) return null;
  const ux = dx / len;
  const uy = dy / len;
  const px = -uy;
  const py = ux;
  const arm = 10;
  const half = 5;
  const ax = tip.x + ux * arm + px * half;
  const ay = tip.y + uy * arm + py * half;
  const bx = tip.x + ux * arm - px * half;
  const by = tip.y + uy * arm - py * half;
  return `M ${ax} ${ay} L ${tip.x} ${tip.y} L ${bx} ${by}`;
}

export function CalloutHandles({
  annotation,
  callout,
  page,
  rotation,
  box,
  fresh,
  onCallout,
  onRelease,
}: CalloutHandlesProps) {
  const [drag, setDrag] = useState<Drag | null>(null);
  const [preview, setPreview] = useState<CalloutLine | null>(null);

  if (callout.points.length < 2) return null;

  const displayed = preview ?? callout;
  const pointsPx = displayed.points.map((p) => pageToBox(p, page, rotation, box));
  const pixelsPerPoint = box.width / displayedSize(page, rotation).widthPt;

  const editableCount = callout.points.length - 1; // tip (0), and knee (1) when 3 points

  const computeAt = (active: Drag, clientX: number, clientY: number): CalloutLine | null => {
    const dx = clientX - active.startClient.x;
    const dy = clientY - active.startClient.y;
    const targetPage = boxToPage(
      { x: active.origPx.x + dx, y: active.origPx.y + dy },
      page,
      rotation,
      box,
    );
    return updateCalloutPoint(annotation.rect, callout, active.index, targetPage, page);
  };

  const startDrag = (index: number) => (event: PointerEvent<HTMLButtonElement>) => {
    if (event.button !== 0 || drag || !fresh) return;
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.setPointerCapture?.(event.pointerId);
    const origPx = pageToBox(callout.points[index]!, page, rotation, box);
    setDrag({
      index,
      pointer: event.pointerId,
      startClient: { x: event.clientX, y: event.clientY },
      origPx,
    });
    setPreview(callout);
  };

  const moveDrag = (event: PointerEvent<HTMLButtonElement>) => {
    if (!drag || event.pointerId !== drag.pointer) return;
    const next = computeAt(drag, event.clientX, event.clientY);
    if (next) setPreview(next);
  };

  const endDrag = (event: PointerEvent<HTMLButtonElement>) => {
    if (!drag || event.pointerId !== drag.pointer) return;
    const active = drag;
    const next = computeAt(active, event.clientX, event.clientY) ?? preview;
    setDrag(null);
    setPreview(null);
    if (!next) return;
    const oldPt = callout.points[active.index]!;
    const newPt = next.points[active.index]!;
    if (Math.hypot(newPt.x - oldPt.x, newPt.y - oldPt.y) > 0.01) {
      onCallout(next);
    }
  };

  const cancelDrag = (event: PointerEvent<HTMLButtonElement>) => {
    if (drag && event.pointerId === drag.pointer) {
      setDrag(null);
      setPreview(null);
    }
  };

  const handleKeyDown = (index: number) => (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onRelease();
      return;
    }
    const dir = ARROWS[event.key];
    if (!dir) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.repeat || !fresh) return;
    const step = (event.shiftKey ? 10 : 1) * pixelsPerPoint;
    const curPx = pageToBox(callout.points[index]!, page, rotation, box);
    const targetPage = boxToPage(
      { x: curPx.x + dir[0] * step, y: curPx.y + dir[1] * step },
      page,
      rotation,
      box,
    );
    const next = updateCalloutPoint(annotation.rect, callout, index, targetPage, page);
    if (next) onCallout(next);
  };

  const svgPoints = pointsPx.map((p) => `${p.x},${p.y}`).join(" ");
  const arrowPath = displayed.arrow && pointsPx.length >= 2 ? arrowHeadPath(pointsPx[0]!, pointsPx[1]!) : null;

  return (
    <div data-callout-handles={annotation.id} className="pointer-events-none absolute inset-0">
      {preview && (
        <svg
          data-callout-preview
          className="pointer-events-none absolute inset-0 size-full overflow-visible"
        >
          <polyline
            points={svgPoints}
            fill="none"
            stroke="currentColor"
            strokeWidth={2}
            strokeDasharray="4 4"
            className="text-primary"
          />
          {arrowPath && (
            <path
              d={arrowPath}
              fill="none"
              stroke="currentColor"
              strokeWidth={2}
              strokeLinecap="round"
              strokeLinejoin="round"
              className="text-primary"
            />
          )}
        </svg>
      )}
      {Array.from({ length: editableCount }, (_, index) => {
        const pt = pointsPx[index]!;
        const isTip = index === 0;
        const label = isTip ? t.calloutTip : t.calloutKnee;
        return (
          <button
            key={isTip ? "tip" : "knee"}
            type="button"
            aria-label={label}
            aria-description={t.calloutHandleHint}
            title={t.calloutHandleHint}
            data-callout-handle={isTip ? "tip" : "knee"}
            className="pointer-events-auto absolute rounded-full border-2 border-primary bg-background shadow outline-offset-2 focus-visible:outline-2 focus-visible:outline-primary touch-none"
            style={{
              left: pt.x - HANDLE_PX / 2,
              top: pt.y - HANDLE_PX / 2,
              width: HANDLE_PX,
              height: HANDLE_PX,
              cursor: "crosshair",
            }}
            onPointerDown={startDrag(index)}
            onPointerMove={moveDrag}
            onPointerUp={endDrag}
            onPointerCancel={cancelDrag}
            onMouseDown={(event) => event.stopPropagation()}
            onClick={(event) => event.stopPropagation()}
            onKeyDown={handleKeyDown(index)}
          />
        );
      })}
    </div>
  );
}
