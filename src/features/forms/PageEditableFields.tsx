// Interactive page overlay for Form Edit Mode (B7-05, #687, ADR 0030):
// - Displays every editable field on the page (including hidden fields and unsigned signature fields)
//   in `/Annots` Tab order.
// - Clicking selects a field (does not fill it); dragging moves it; 8 handles resize it.
// - Keyboard: Arrow / Shift+Arrow moves 1/10 pt; Ctrl+Arrow / Ctrl+Shift+Arrow resizes 1/10 pt;
//   Delete/Backspace removes; Esc deselects (next Esc exits mode).
// - When a `placingKind` is active, dragging draws a new field rect (or clicking/Enter places at
//   the cursor / visible center).

import { Fragment, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";

import {
  dragged,
  HANDLES,
  keptOnPage,
  moved,
  rectOfBox,
  type Box,
  type Handle,
} from "@/features/annotations/tools";
import type { DetectedFieldsReview } from "@/features/forms/fieldDetection";
import {
  defaultFieldRectAt,
  keyboardMoveFieldRect,
  keyboardResizeFieldRect,
} from "@/features/forms/formEditModel";
import type { FormSource } from "@/features/forms/source";
import type { PageSize, Rotation } from "@/features/shell/model";
import { type BoxRect } from "@/features/viewer/detail";
import {
  boxToPage,
  displayedSize,
  rectToBox,
  type PageBox,
} from "@/features/viewer/layout";
import { strings } from "@/i18n";
import {
  LIMITS,
  type DocumentId,
  type EditableFormField,
  type FieldId,
  type NewFieldKind,
  type PageFieldProperties,
  type Rect,
} from "@/ipc/generated/contract";

const t = strings.forms.editMode;

const ARROWS: Record<string, [number, number] | undefined> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

const AT: Record<Handle, [number, number]> = {
  nw: [0, 0],
  n: [0.5, 0],
  ne: [1, 0],
  e: [1, 0.5],
  se: [1, 1],
  s: [0.5, 1],
  sw: [0, 1],
  w: [0, 0.5],
};

const CURSOR: Record<Handle, string> = {
  nw: "nwse-resize",
  se: "nwse-resize",
  ne: "nesw-resize",
  sw: "nesw-resize",
  n: "ns-resize",
  s: "ns-resize",
  e: "ew-resize",
  w: "ew-resize",
};

const HANDLE_PX = 10;

export type FormEditSession = {
  active: boolean;
  placingKind: NewFieldKind | null;
  selected: { page: number; id: FieldId } | null;
  showTabNumbers: boolean;
  onSelect: (target: { page: number; id: FieldId } | null) => void;
  onCancelPlacing: () => void;
  onExitMode: () => void;
  onPageLoaded: (page: number, doc: DocumentId, result: PageFieldProperties) => void;
  onAddField: (page: number, kind: NewFieldKind, rect: Rect) => void;
  onMoveField: (field: FieldId, rect: Rect) => void;
  onDeleteField: (field: FieldId) => void;
  /** The suggested fields being looked at (B9-09, #929). */
  detected?: {
    review: DetectedFieldsReview;
    busy: boolean;
    onTick: (places: readonly number[], ticked: boolean) => void;
  };
};

type PageEditableFieldsProps = {
  source: FormSource;
  session: FormEditSession;
  doc: DocumentId;
  index: number;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  left: number;
  view: BoxRect | null;
  isCurrentPage: boolean;
  delayMs: number;
};

type DragState = {
  fieldId: FieldId;
  handle: Handle | "move";
  pointer: number;
  startX: number;
  startY: number;
  originArea: Box;
  originRect: Rect;
};

type PlaceDrag = {
  pointer: number;
  startX: number;
  startY: number;
  currentX: number;
  currentY: number;
};

export function PageEditableFields({
  source,
  session,
  doc,
  index,
  page,
  rotation,
  box,
  left,
  view,
  isCurrentPage,
  delayMs,
}: PageEditableFieldsProps) {
  const [loaded, setLoaded] = useState<{ doc: DocumentId; fields: EditableFormField[] } | null>(null);
  const [drag, setDrag] = useState<DragState | null>(null);
  const [dragPreview, setDragPreview] = useState<Box | null>(null);
  const [placeDrag, setPlaceDrag] = useState<PlaceDrag | null>(null);
  const selectedBtnRef = useRef<HTMLButtonElement | null>(null);
  const placeOverlayRef = useRef<HTMLDivElement | null>(null);

  const onPageLoadedRef = useRef(session.onPageLoaded);
  useEffect(() => {
    onPageLoadedRef.current = session.onPageLoaded;
  });

  useEffect(() => {
    let current = true;
    const load = () =>
      source.fieldProperties(doc, index).then(
        (result) => {
          if (!current) return;
          onPageLoadedRef.current(index, doc, result);
          if (result.status === "usable") {
            setLoaded({ doc, fields: result.fields });
          } else {
            setLoaded({ doc, fields: [] });
          }
        },
        () => {},
      );
    const timer = delayMs > 0 ? window.setTimeout(load, delayMs) : undefined;
    if (timer === undefined) void load();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [source, doc, index, delayMs]);

  const fresh = loaded?.doc === doc;
  const fields = loaded?.fields ?? [];
  const selectedId = session.selected?.page === index ? session.selected.id : null;

  // Focus the selected field outline when selection changes via click or Tab-order list (unless user
  // is currently editing inside the properties/Tab-order inspector panel or a dialog).
  useEffect(() => {
    if (selectedId === null || session.placingKind !== null) return;
    const btn = selectedBtnRef.current;
    if (!btn || document.activeElement === btn) return;
    if (document.activeElement?.closest('[data-form-edit-panel], [role="dialog"]')) return;
    btn.focus();
  }, [selectedId, loaded, session.placingKind]);

  const pixelsPerPoint = box.width / displayedSize(page, rotation).widthPt;
  const minSidePx = LIMITS.minFieldSidePt * pixelsPerPoint;

  const startDrag =
    (field: EditableFormField, area: Box, handle: Handle | "move") =>
    (event: PointerEvent<HTMLElement>) => {
      if (event.button !== 0 || drag || !fresh) return;
      event.preventDefault();
      event.stopPropagation();
      event.currentTarget.setPointerCapture?.(event.pointerId);
      if (selectedId !== field.id) {
        session.onSelect({ page: index, id: field.id });
      }
      setDrag({
        fieldId: field.id,
        handle,
        pointer: event.pointerId,
        startX: event.clientX,
        startY: event.clientY,
        originArea: area,
        originRect: field.rect,
      });
      setDragPreview(area);
    };

  const computeDragBox = (event: PointerEvent<HTMLElement>, state: DragState): Box => {
    const dx = event.clientX - state.startX;
    const dy = event.clientY - state.startY;
    return state.handle === "move"
      ? moved(state.originArea, dx, dy)
      : dragged(state.originArea, state.handle, dx, dy, minSidePx, false);
  };

  const onDragMove = (event: PointerEvent<HTMLElement>) => {
    if (!drag || event.pointerId !== drag.pointer) return;
    setDragPreview(computeDragBox(event, drag));
  };

  const onDragEnd = (event: PointerEvent<HTMLElement>) => {
    if (!drag || event.pointerId !== drag.pointer) return;
    const finalBox = computeDragBox(event, drag);
    const state = drag;
    setDrag(null);
    setDragPreview(null);
    const raw = rectOfBox(finalBox, page, rotation, box);
    const nextRect =
      state.handle === "move"
        ? keptOnPage(raw, page)
        : {
            x0: Math.max(0, Math.min(raw.x0, page.widthPt - LIMITS.minFieldSidePt)),
            y0: Math.max(0, Math.min(raw.y0, page.heightPt - LIMITS.minFieldSidePt)),
            x1: Math.max(
              Math.max(0, Math.min(raw.x0, page.widthPt - LIMITS.minFieldSidePt)) + LIMITS.minFieldSidePt,
              Math.min(raw.x1, page.widthPt),
            ),
            y1: Math.max(
              Math.max(0, Math.min(raw.y0, page.heightPt - LIMITS.minFieldSidePt)) + LIMITS.minFieldSidePt,
              Math.min(raw.y1, page.heightPt),
            ),
          };
    const old = state.originRect;
    const unchanged =
      Math.abs(nextRect.x0 - old.x0) < 0.01 &&
      Math.abs(nextRect.y0 - old.y0) < 0.01 &&
      Math.abs(nextRect.x1 - old.x1) < 0.01 &&
      Math.abs(nextRect.y1 - old.y1) < 0.01;
    if (!unchanged) {
      session.onMoveField(state.fieldId, nextRect);
    }
  };

  const onDragCancel = (event: PointerEvent<HTMLElement>) => {
    if (!drag || event.pointerId !== drag.pointer) return;
    setDrag(null);
    setDragPreview(null);
  };

  const onFieldKeyDown = (field: EditableFormField, isSelected: boolean) => (event: KeyboardEvent<HTMLButtonElement>) => {
    if (event.key === "Escape") {
      if (isSelected) {
        event.preventDefault();
        event.stopPropagation();
        session.onSelect(null);
      }
      return;
    }
    if ((event.key === "Delete" || event.key === "Backspace") && fresh) {
      event.preventDefault();
      event.stopPropagation();
      session.onDeleteField(field.id);
      return;
    }
    const dir = ARROWS[event.key];
    if (dir && fresh && !event.altKey && !event.metaKey) {
      event.preventDefault();
      event.stopPropagation();
      if (event.repeat) return;
      const stepPt = event.shiftKey ? 10 : 1;
      const [dx, dy] = dir;
      const nextRect = event.ctrlKey
        ? keyboardResizeFieldRect(field.rect, dx * stepPt, dy * stepPt, page, rotation, box)
        : keyboardMoveFieldRect(field.rect, dx * stepPt, dy * stepPt, page, rotation, box);
      const old = field.rect;
      const unchanged =
        Math.abs(nextRect.x0 - old.x0) < 0.01 &&
        Math.abs(nextRect.y0 - old.y0) < 0.01 &&
        Math.abs(nextRect.x1 - old.x1) < 0.01 &&
        Math.abs(nextRect.y1 - old.y1) < 0.01;
      if (!unchanged) {
        session.onMoveField(field.id, nextRect);
      }
    }
  };

  const localPoint = (event: PointerEvent<HTMLElement>) => {
    const rect = event.currentTarget.getBoundingClientRect();
    return {
      x: Math.max(0, Math.min(event.clientX - rect.left, box.width)),
      y: Math.max(0, Math.min(event.clientY - rect.top, box.height)),
    };
  };

  const onPlacePointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 || !session.placingKind) return;
    event.preventDefault();
    event.stopPropagation();
    event.currentTarget.setPointerCapture?.(event.pointerId);
    const pt = localPoint(event);
    setPlaceDrag({
      pointer: event.pointerId,
      startX: pt.x,
      startY: pt.y,
      currentX: pt.x,
      currentY: pt.y,
    });
  };

  const onPlacePointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!placeDrag || event.pointerId !== placeDrag.pointer) return;
    const pt = localPoint(event);
    setPlaceDrag((prev) => (prev ? { ...prev, currentX: pt.x, currentY: pt.y } : null));
  };

  const onPlacePointerUp = (event: PointerEvent<HTMLDivElement>) => {
    if (!placeDrag || event.pointerId !== placeDrag.pointer || !session.placingKind) return;
    const pt = localPoint(event);
    const kind = session.placingKind;
    const x0 = Math.min(placeDrag.startX, pt.x);
    const y0 = Math.min(placeDrag.startY, pt.y);
    const x1 = Math.max(placeDrag.startX, pt.x);
    const y1 = Math.max(placeDrag.startY, pt.y);
    setPlaceDrag(null);
    const draggedBox: Box = { left: x0, top: y0, width: x1 - x0, height: y1 - y0 };
    const rawRect = rectOfBox(draggedBox, page, rotation, box);
    const wideEnough =
      rawRect.x1 - rawRect.x0 >= LIMITS.minFieldSidePt &&
      rawRect.y1 - rawRect.y0 >= LIMITS.minFieldSidePt;
    const rect = wideEnough
      ? keptOnPage(rawRect, page)
      : defaultFieldRectAt(
          kind,
          boxToPage({ x: pt.x, y: pt.y }, page, rotation, box),
          page,
        );
    session.onAddField(index, kind, rect);
  };

  const onPlacePointerCancel = (event: PointerEvent<HTMLDivElement>) => {
    if (placeDrag && event.pointerId === placeDrag.pointer) setPlaceDrag(null);
  };

  const onPlaceKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!session.placingKind) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      session.onCancelPlacing();
    } else if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      event.stopPropagation();
      const centerBox = view
        ? { x: view.left + view.width / 2, y: view.top + view.height / 2 }
        : { x: box.width / 2, y: box.height / 2 };
      const centerPage = boxToPage(centerBox, page, rotation, box);
      session.onAddField(index, session.placingKind, defaultFieldRectAt(session.placingKind, centerPage, page));
    }
  };

  const placePreviewBox: Box | null = placeDrag
    ? {
        left: Math.min(placeDrag.startX, placeDrag.currentX),
        top: Math.min(placeDrag.startY, placeDrag.currentY),
        width: Math.abs(placeDrag.currentX - placeDrag.startX),
        height: Math.abs(placeDrag.currentY - placeDrag.startY),
      }
    : null;

  return (
    <div
      data-page-editable-fields={index + 1}
      aria-busy={fresh ? undefined : true}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {fields.map((field, tabIndex) => {
        const area = rectToBox(field.rect, page, rotation, box);
        const isSelected = field.id === selectedId;
        const displayName = field.name || t.unnamedField;
        const kindLabel = t.kinds[field.kind];
        return (
          <Fragment key={field.id}>
            <button
              ref={isSelected ? selectedBtnRef : undefined}
              type="button"
              data-editable-field={field.id}
              data-field-kind={field.kind}
              data-field-hidden={field.hidden || undefined}
              aria-label={t.fieldOutlineLabel(displayName, kindLabel, field.hidden)}
              aria-pressed={isSelected}
              aria-description={t.moveResizeHint}
              className={`pointer-events-auto absolute box-border flex items-start justify-between overflow-hidden rounded-[2px] text-left text-[10px] leading-none outline-offset-1 focus-visible:outline-2 focus-visible:outline-primary ${
                isSelected
                  ? "border-2 border-primary bg-primary/15"
                  : field.hidden
                    ? "border border-dashed border-amber-600/80 bg-amber-500/15 hover:bg-amber-500/25"
                    : "border border-sky-600/80 bg-sky-500/10 hover:bg-sky-500/20"
              }`}
              style={{ left: area.left, top: area.top, width: area.width, height: area.height }}
              onClick={(event) => {
                event.preventDefault();
                event.stopPropagation();
                session.onSelect({ page: index, id: field.id });
              }}
              onPointerDown={isSelected ? startDrag(field, area, "move") : undefined}
              onPointerMove={isSelected ? onDragMove : undefined}
              onPointerUp={isSelected ? onDragEnd : undefined}
              onPointerCancel={isSelected ? onDragCancel : undefined}
              onKeyDown={onFieldKeyDown(field, isSelected)}
            >
              {session.showTabNumbers && (
                <span
                  data-tab-order-badge={tabIndex + 1}
                  className="rounded-br bg-primary px-1 py-0.5 font-mono text-[10px] font-semibold text-primary-foreground"
                >
                  {tabIndex + 1}
                </span>
              )}
              <span className="truncate px-1 py-0.5 text-[10px] font-medium text-foreground/85">
                {displayName}
              </span>
              {field.hidden && (
                <span className="shrink-0 rounded-bl bg-amber-600 px-1 py-0.5 text-[9px] text-white">
                  {t.hiddenBadge}
                </span>
              )}
            </button>
            {isSelected && fresh && session.placingKind === null && (
              <div
                data-field-handles={field.id}
                aria-hidden
                className="pointer-events-none absolute"
                style={{ left: area.left, top: area.top, width: area.width, height: area.height }}
              >
                {HANDLES.map((handle) => (
                  <div
                    key={handle}
                    data-field-handle={handle}
                    className="pointer-events-auto absolute rounded-[2px] border border-primary bg-background"
                    style={{
                      left: `calc(${AT[handle][0] * 100}% - ${HANDLE_PX / 2}px)`,
                      top: `calc(${AT[handle][1] * 100}% - ${HANDLE_PX / 2}px)`,
                      width: HANDLE_PX,
                      height: HANDLE_PX,
                      cursor: CURSOR[handle],
                    }}
                    onPointerDown={startDrag(field, area, handle)}
                    onPointerMove={onDragMove}
                    onPointerUp={onDragEnd}
                    onPointerCancel={onDragCancel}
                  />
                ))}
              </div>
            )}
          </Fragment>
        );
      })}
      {dragPreview && (
        <div
          data-field-move-preview
          className="pointer-events-none absolute border-2 border-dashed border-primary bg-primary/10"
          style={{
            left: dragPreview.left,
            top: dragPreview.top,
            width: dragPreview.width,
            height: dragPreview.height,
          }}
        />
      )}
      {session.placingKind !== null && (
        <div
          ref={placeOverlayRef}
          data-form-place-page={index + 1}
          role="application"
          tabIndex={isCurrentPage ? 0 : -1}
          aria-label={t.placingHint(t.kinds[session.placingKind])}
          className="pointer-events-auto absolute inset-0 cursor-crosshair touch-none outline-none focus-visible:ring-2 focus-visible:ring-primary focus-visible:ring-inset"
          onPointerDown={onPlacePointerDown}
          onPointerMove={onPlacePointerMove}
          onPointerUp={onPlacePointerUp}
          onPointerCancel={onPlacePointerCancel}
          onKeyDown={onPlaceKeyDown}
        >
          {placePreviewBox && (
            <div
              data-form-place-preview
              className="pointer-events-none absolute border-2 border-dashed border-primary bg-primary/15"
              style={{
                left: placePreviewBox.left,
                top: placePreviewBox.top,
                width: placePreviewBox.width,
                height: placePreviewBox.height,
              }}
            />
          )}
        </div>
      )}
    </div>
  );
}
