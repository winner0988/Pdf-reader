// A page's annotations over it (B2-07, docs/architecture/annotations.md): MuPDF draws them on the
// page; here each gets a focusable outline, so that it can be chosen with the keyboard (or with
// a click, which the view finds by position: the outlines let the pointer through, so text under
// a highlighter mark can still be selected), and the chosen one a small toolbar. A chosen drawing
// or stamp can also be moved and resized (B2-08): by dragging, or with the arrow keys; a picture
// of the user's own can be turned too (B3-01): by dragging its handle, with the buttons in its
// toolbar, or with the keys [ and ]; so can a text box (B2-30), which also has Enter and a button
// to change what it says.

import { ChevronDown, Cloud, MessageSquare, Pencil, RotateCcw, RotateCw, Trash2 } from "lucide-react";
import { Fragment, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";

import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { defaultCalloutForRect, keepCalloutMoveOnPage } from "@/features/annotations/callout";
import { CalloutHandles } from "@/features/annotations/CalloutHandles";
import {
  InlineTextEditor,
  type InlineTextDraft,
  type InlineTextEditorHandle,
} from "@/features/annotations/InlineTextEditor";
import { LineHandles } from "@/features/annotations/LineHandles";
import { annotationLabel, HIGHLIGHT_COLORS, SWATCH } from "@/features/annotations/model";
import { MoveResize } from "@/features/annotations/MoveResize";
import { PictureTurn } from "@/features/annotations/PictureTurn";
import { PolygonHandles } from "@/features/annotations/PolygonHandles";
import type { AnnotationsApi, AnnotationSource } from "@/features/annotations/source";
import {
  DEFAULT_TEXT_SIZE,
  fontNamed,
  settleVariant,
  sizeAllowed,
  TEXT_COLORS,
  variantOf,
} from "@/features/annotations/textBox";
import { TextBoxToolbar } from "@/features/annotations/TextBoxToolbar";
import { normalizeAngle, TURN_STEP_DEGREES } from "@/features/annotations/turn";
import {
  INK_COLORS,
  INK_SWATCH,
  INK_WIDTHS,
  keepLineOnPage,
  keepVerticesOnPage,
  keptOnPage,
  moved,
  polygonMoveRect,
  rectOfBox,
  shapeSupportsCloudy,
  type Box,
} from "@/features/annotations/tools";
import type { TextBoxTarget } from "@/features/annotations/useAnnotations";
import type { PageSize, Rotation } from "@/features/shell/model";
import { boxToPage, displayedSize, pageToBox, rectToBox, type PageBox } from "@/features/viewer/layout";
import { errorCodeOf, type PageRenderer } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import {
  LIMITS,
  type AnnotationId,
  type CalloutLine,
  type DocumentId,
  type Edit,
  type FontId,
  type FontInfo,
  type HighlightColor,
  type InkColor,
  type InkWidth,
  type PageAnnotation,
  type Point,
  type Rect,
  type Rgb,
  type Rotation as ContractRotation,
  type TextAlign,
  type TextBoxInfo,
  type TextBoxStyle,
} from "@/ipc/generated/contract";

const t = strings.annotations;
const e = strings.annotations.textBoxEditor;

/** Approximate floating toolbar height (CSS px) for above/below placement. */
const SELECTED_TOOLBAR_HEIGHT_PX = 136;

export type InlineTextBoxSession = {
  target: TextBoxTarget | null;
  lastFamily: string | undefined;
  setEditor: (handle: InlineTextEditorHandle | null) => void;
  onSave: (draft: InlineTextDraft, options?: { restoreFocus?: boolean }) => Promise<string | null>;
  onCancel: (options?: { restoreFocus?: boolean }) => void;
};

/** What each arrow key moves a drawing or stamp: along x and along y, on the screen. */
const ARROWS: Record<string, [number, number] | undefined> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

type PageAnnotationsProps = {
  source: AnnotationSource;
  /** Optional text-box commands for inline editing and the selected text box floating toolbar. */
  api?: AnnotationsApi;
  doc: DocumentId;
  index: number;
  page: PageSize;
  rotation: Rotation;
  contractRotation?: ContractRotation;
  scale?: number;
  renderer?: PageRenderer;
  box: PageBox;
  left: number;
  delayMs: number;
  /** The chosen annotation, when it is on this page. */
  chosen: AnnotationId | null;
  onChoose: (annotation: AnnotationId | null) => void;
  /** Lets go of the chosen annotation and gives the focus back to the view (Esc). */
  onRelease: () => void;
  /** Changes an annotation; without it (the author does not allow it) they can only be looked at. */
  onEdit?: (edit: Edit) => void;
  /** Asks for a note's new text (the shell's dialog). */
  onEditNote?: (page: number, annotation: PageAnnotation) => void;
  /** Opens the reply thread dialog for any annotation (B5-08). */
  onOpenReplies?: (page: number, annotation: PageAnnotation) => void;
  /** Starts editing a text box inline on the page (#719). */
  onEditTextBox?: (page: number, annotation: PageAnnotation, clickClient?: { x: number; y: number }) => void;
  /** Active inline text box editor session, when one is open on any page. */
  inlineTextBox?: InlineTextBoxSession;
  /** Says what went wrong or notices (such as a view-only font) in the status bar. */
  onProblem?: (text: string) => void;
};

/** The kinds that can be moved and resized; a redaction mark is only an area until it is applied (B2-19). */
const MOVABLE = new Set([
  "ink",
  "stamp",
  "symbol",
  "textBox",
  "redaction",
  "rectangle",
  "ellipse",
  "line",
  "arrow",
  "polygon",
  "polyLine",
]);

export function PageAnnotations({
  source,
  api,
  doc,
  index,
  page,
  rotation,
  contractRotation = "none",
  scale = 1,
  renderer,
  box,
  left,
  delayMs,
  chosen,
  onChoose,
  onRelease,
  onEdit,
  onEditNote,
  onOpenReplies,
  onEditTextBox,
  inlineTextBox,
  onProblem,
}: PageAnnotationsProps) {
  // The annotations of the last document that answered. An edit gives the document a new id; the
  // annotation the user is on keeps its outline, and with it the focus, until the new list arrives
  // (#402).
  const [loaded, setLoaded] = useState<{ doc: DocumentId; annotations: PageAnnotation[] } | null>(null);
  // The focus is on an outline or a toolbar of this page. It has left only when something else gets
  // it: one taken off the page takes the focus to nowhere (WebView2 blurs it as it goes, with no
  // element to go to), and so does the window losing it, and this stays true then.
  const focusInside = useRef(false);

  useEffect(() => {
    let current = true;
    const load = () =>
      source.annotations(doc, index).then(
        (annotations) => {
          if (current) setLoaded({ doc, annotations });
        },
        // No outlines is better than an error: the page still shows them.
        () => {},
      );
    // Like renders: pages that only flash by during a fast scroll are not asked.
    const timer = delayMs > 0 ? window.setTimeout(load, delayMs) : undefined;
    if (timer === undefined) void load();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [source, doc, index, delayMs]);

  // Whether the list is of the document the page shows, and not of the one before an edit.
  const fresh = loaded?.doc === doc;
  const annotations = loaded?.annotations ?? [];
  const chosenOne = chosen === null ? null : (annotations.find((annotation) => annotation.id === chosen) ?? null);
  // An edit (a new document) can take the chosen annotation away.
  const gone = chosen !== null && fresh && chosenOne === null;
  useEffect(() => {
    if (!gone) return;
    if (focusInside.current && (document.activeElement === null || document.activeElement === document.body)) {
      // The focus went with it (Delete, say): the view gets it back, as with Esc.
      focusInside.current = false;
      onRelease();
    } else onChoose(null);
  }, [gone, onChoose, onRelease]);

  const inlineTarget = inlineTextBox?.target && inlineTextBox.target.page === index ? inlineTextBox.target : null;
  const editingTextBoxId = inlineTarget?.kind === "edit" ? inlineTarget.annotation.id : null;

  // When an annotation is chosen (e.g. from the sidebar), focus its outline once the page's
  // annotations are loaded (B4-06). Never steal focus while an inline text editor or dialog is open.
  const chosenBtnRef = useRef<HTMLButtonElement | null>(null);
  useEffect(() => {
    if (inlineTarget !== null) return;
    if (chosen !== null && chosenBtnRef.current && document.activeElement !== chosenBtnRef.current) {
      if (
        !document.activeElement?.closest(
          '[role="dialog"], [data-inline-text-editor], [data-text-box-toolbar], [data-callout-handles], [data-polygon-handles]',
        )
      ) {
        chosenBtnRef.current.focus();
      }
    }
  }, [chosen, loaded, inlineTarget]);

  const prepareTextBox = api?.prepareTextBox;
  const prepareProbe = useMemo(
    () => (prepareTextBox ? (sample: string, fontId: FontId) => prepareTextBox(doc, sample, fontId) : undefined),
    [prepareTextBox, doc],
  );

  if (annotations.length === 0 && inlineTarget === null) return null;
  // Nothing is changed from the list of the document before an edit, and no editor starts from it:
  // they wait for the new list.
  const change = (edit: Edit) => {
    if (fresh) onEdit?.(edit);
  };
  const remove = (annotation: PageAnnotation) => {
    const replyCount = annotation.replies?.length ?? 0;
    change({ kind: "deleteAnnotation", page: index, annotation: annotation.id });
    if (replyCount > 0) {
      onProblem?.(t.deletedWithReplies(replyCount));
    }
  };
  const place = (annotation: PageAnnotation, rect: Rect) =>
    change({ kind: "setAnnotationRect", page: index, annotation: annotation.id, rect });
  const placeLine = (annotation: PageAnnotation, from: Point, to: Point) =>
    change({ kind: "setLineEnds", page: index, annotation: annotation.id, from, to });
  const setShapeStyle = (annotation: PageAnnotation, color: InkColor, width: InkWidth) =>
    change({ kind: "setShapeStyle", page: index, annotation: annotation.id, color, width });
  const setShapeVertices = (annotation: PageAnnotation, vertices: Point[]) =>
    change({ kind: "setShapeVertices", page: index, annotation: annotation.id, vertices });
  const setShapeCloudy = (annotation: PageAnnotation, cloudy: boolean) =>
    change({ kind: "setShapeCloudy", page: index, annotation: annotation.id, cloudy });
  const setTextBoxCallout = (annotation: PageAnnotation, callout: CalloutLine | null) =>
    change({ kind: "setTextBoxCallout", page: index, annotation: annotation.id, callout });
  // A picture is turned to an angle (B3-01), not by a step on top of what the page last heard.
  const turnTo = (annotation: PageAnnotation, degrees: number) =>
    change({ kind: "setPictureAngle", page: index, annotation: annotation.id, degrees: normalizeAngle(degrees) });
  const editNote = (annotation: PageAnnotation) => {
    if (fresh) onEditNote?.(index, annotation);
  };
  const openReplies = (annotation: PageAnnotation) => {
    if (fresh) onOpenReplies?.(index, annotation);
  };
  const editTextBox =
    onEditTextBox &&
    ((annotation: PageAnnotation, clickClient?: { x: number; y: number }) => {
      if (!fresh) return;
      if (clickClient) onEditTextBox(index, annotation, clickClient);
      else onEditTextBox(index, annotation);
    });
  const pixelsPerPoint = box.width / displayedSize(page, rotation).widthPt;
  const keys = (annotation: PageAnnotation, area: Box) => (event: KeyboardEvent) => {
    if ((event.key === "Delete" || event.key === "Backspace") && onEdit) {
      event.preventDefault();
      remove(annotation);
    } else if (event.key === "Escape") {
      event.preventDefault();
      onRelease();
    } else if (event.key === "Enter" && annotation.kind === "textBox" && onEdit && editTextBox) {
      // Enter changes what a text box says: the keyboard's way to the dialog.
      event.preventDefault();
      if (!event.repeat) editTextBox(annotation);
    } else if ((event.key === "[" || event.key === "]") && onEdit && annotation.picture) {
      // A picture is turned a step at a time, the way the bracket points (B3-01).
      event.preventDefault();
      if (event.repeat) return;
      const by = event.key === "]" ? TURN_STEP_DEGREES : -TURN_STEP_DEGREES;
      turnTo(annotation, annotation.picture.angle + by);
    } else if (ARROWS[event.key] && onEdit && MOVABLE.has(annotation.kind)) {
      // A drawing, a stamp, a shape or a text box moves a point at a time, ten with Shift, the way the arrows point.
      event.preventDefault();
      // Each press is an edit of its own, made on the document as the one before left it: a held
      // key would send them faster than the document is ready for the next.
      if (event.repeat) return;
      const [dx, dy] = ARROWS[event.key]!;
      const step = (event.shiftKey ? 10 : 1) * pixelsPerPoint;
      if (annotation.kind === "line" || annotation.kind === "arrow") {
        const fromPt: Point = annotation.lineEnds?.from ?? { x: annotation.rect.x0, y: annotation.rect.y0 };
        const toPt: Point = annotation.lineEnds?.to ?? { x: annotation.rect.x1, y: annotation.rect.y1 };
        const p1 = pageToBox(fromPt, page, rotation, box);
        const p2 = pageToBox(toPt, page, rotation, box);
        const nextFrom = boxToPage({ x: p1.x + dx * step, y: p1.y + dy * step }, page, rotation, box);
        const nextTo = boxToPage({ x: p2.x + dx * step, y: p2.y + dy * step }, page, rotation, box);
        const kept = keepLineOnPage(nextFrom, nextTo, page);
        placeLine(annotation, kept.from, kept.to);
      } else if (annotation.kind === "polygon" || annotation.kind === "polyLine") {
        const verts = annotation.vertices ?? [];
        if (verts.length >= 2) {
          const p0 = pageToBox(verts[0]!, page, rotation, box);
          const nextP0 = boxToPage({ x: p0.x + dx * step, y: p0.y + dy * step }, page, rotation, box);
          const clamped = keepVerticesOnPage(verts, nextP0.x - verts[0]!.x, nextP0.y - verts[0]!.y, page);
          if (Math.hypot(clamped.dx, clamped.dy) > 1e-4) {
            place(annotation, polygonMoveRect(annotation.rect, clamped.dx, clamped.dy));
          }
        }
      } else {
        const movedRect = rectOfBox(moved(area, dx * step, dy * step), page, rotation, box);
        const nextRect = annotation.callout
          ? keepCalloutMoveOnPage(
              annotation.rect,
              annotation.callout,
              movedRect.x0 - annotation.rect.x0,
              movedRect.y0 - annotation.rect.y0,
              page,
            )
          : keptOnPage(movedRect, page);
        place(annotation, nextRect);
      }
    }
  };
  return (
    <div
      data-page-annotations={index + 1}
      // An edit was just made: these are the annotations before it, until the new list arrives.
      aria-busy={fresh ? undefined : true}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
      onFocus={() => {
        focusInside.current = true;
      }}
      onBlur={(event) => {
        const to = event.relatedTarget;
        if (to instanceof Node && !event.currentTarget.contains(to)) focusInside.current = false;
      }}
    >
      {annotations.map((annotation) => {
        const area = rectToBox(annotation.rect, page, rotation, box);
        const isChosen = annotation.id === chosen;
        const isEditingThis = annotation.id === editingTextBoxId;
        const movable = onEdit !== undefined && MOVABLE.has(annotation.kind);
        const isLine = annotation.kind === "line" || annotation.kind === "arrow";
        const isPoly = annotation.kind === "polygon" || annotation.kind === "polyLine";
        const isThin = isLine || isPoly;
        const btnWidth = isThin ? Math.max(area.width, 16) : area.width;
        const btnHeight = isThin ? Math.max(area.height, 16) : area.height;
        const btnLeft = isThin && area.width < 16 ? area.left - (16 - area.width) / 2 : area.left;
        const btnTop = isThin && area.height < 16 ? area.top - (16 - area.height) / 2 : area.top;
        return (
          // The chosen one's toolbar follows its outline, so that Tab goes from one to the other.
          <Fragment key={annotation.id}>
            <button
              ref={isChosen ? chosenBtnRef : undefined}
              type="button"
              aria-label={annotationLabel(annotation)}
              aria-pressed={isChosen}
              aria-description={
                movable
                  ? annotation.picture
                    ? t.moveTurnHint
                    : isLine
                    ? t.moveLineHint
                    : isPoly
                    ? t.movePolygonHint
                    : t.moveHint
                  : undefined
              }
              data-annotation={annotation.kind}
              data-callout={annotation.callout ? "true" : undefined}
              title={annotation.kind === "redaction" ? t.kind.redaction : undefined}
              // The pointer goes through: a click is found by position (DocumentView).
              // While inline-editing this text box, keep the outline button mounted (invisible) so
              // Escape can restore focus straight back to it (#402).
              className={`absolute rounded-[2px] outline-offset-2 focus-visible:outline-2 focus-visible:outline-primary aria-pressed:outline-2 aria-pressed:outline-primary aria-pressed:outline-dashed ${
                annotation.kind === "redaction" ? "border border-red-500/80 bg-red-500/15" : ""
              } ${isEditingThis ? "opacity-0" : ""}`}
              style={{ left: btnLeft, top: btnTop, width: btnWidth, height: btnHeight }}
              onFocus={() => {
                if (chosen !== annotation.id) {
                  onChoose(annotation.id);
                }
              }}
              onKeyDown={keys(annotation, area)}
            />
            {/* The handles are for the annotation as the page shows it: not on the list before an edit. */}
            {isChosen && !isEditingThis && movable && fresh && isLine && (
              <LineHandles
                annotation={annotation}
                page={page}
                rotation={rotation}
                box={box}
                onPlaceLine={(from, to) => placeLine(annotation, from, to)}
              />
            )}
            {isChosen && !isEditingThis && movable && isPoly && (
              <PolygonHandles
                annotation={annotation}
                page={page}
                rotation={rotation}
                box={box}
                fresh={fresh}
                onVertices={(vertices) => setShapeVertices(annotation, vertices)}
                onMove={(rect) => place(annotation, rect)}
                onReturnToShape={() => chosenBtnRef.current?.focus()}
              />
            )}
            {isChosen && !isEditingThis && movable && fresh && !isLine && !isPoly && (
              <MoveResize
                annotation={annotation}
                page={page}
                rotation={rotation}
                box={box}
                area={area}
                onPlace={(rect) => place(annotation, rect)}
                onDoubleClick={
                  annotation.kind === "textBox" && editTextBox
                    ? (client) => editTextBox(annotation, client)
                    : undefined
                }
              />
            )}
            {isChosen && !isEditingThis && movable && fresh && annotation.picture && (
              <PictureTurn
                picture={annotation.picture}
                rect={annotation.rect}
                page={page}
                rotation={rotation}
                box={box}
                onTurn={(degrees) => turnTo(annotation, degrees)}
              />
            )}
            {isChosen && !isEditingThis && movable && annotation.callout && (
              <CalloutHandles
                annotation={annotation}
                callout={annotation.callout}
                page={page}
                rotation={rotation}
                box={box}
                fresh={fresh}
                onCallout={(callout) => setTextBoxCallout(annotation, callout)}
                onRelease={onRelease}
              />
            )}
            {isChosen && !isEditingThis && annotation.kind === "textBox" && api?.getTextBox && api.getFonts ? (
              <SelectedTextBoxToolbar
                annotation={annotation}
                doc={doc}
                pageIndex={index}
                area={area}
                boxWidth={box.width}
                api={api}
                allowed={onEdit !== undefined && fresh}
                onEditTextBox={editTextBox ? () => editTextBox(annotation) : undefined}
                onToggleCallout={() =>
                  setTextBoxCallout(
                    annotation,
                    annotation.callout ? null : defaultCalloutForRect(annotation.rect, page),
                  )
                }
                onToggleCalloutArrow={
                  annotation.callout
                    ? () =>
                        setTextBoxCallout(annotation, {
                          ...annotation.callout!,
                          arrow: !annotation.callout!.arrow,
                        })
                    : undefined
                }
                onDelete={() => remove(annotation)}
                onOpenReplies={onOpenReplies ? () => openReplies(annotation) : undefined}
                onApply={change}
                onProblem={onProblem}
                onRelease={onRelease}
                onFallbackKeys={keys(annotation, area)}
              />
            ) : (
              isChosen &&
              !isEditingThis && (
                <AnnotationToolbar
                  annotation={annotation}
                  // Above it (and above the handle that turns a picture), unless there is no room on the page.
                  top={
                    area.top >= (annotation.picture ? 72 : 40)
                      ? area.top - (annotation.picture ? 72 : 40)
                      : area.top + area.height + 4
                  }
                  left={Math.max(0, Math.min(area.left, box.width - 240))}
                  allowed={onEdit !== undefined}
                  onColor={(color) =>
                    change({ kind: "setHighlightColor", page: index, annotation: annotation.id, color })
                  }
                  onShapeColor={(color) =>
                    setShapeStyle(annotation, color, annotation.shapeWidth ?? "medium")
                  }
                  onShapeWidth={(width) =>
                    setShapeStyle(annotation, annotation.shapeColor ?? "black", width)
                  }
                  onShapeCloudy={
                    shapeSupportsCloudy(annotation.kind)
                      ? (cloudy) => setShapeCloudy(annotation, cloudy)
                      : undefined
                  }
                  onEditNote={() => editNote(annotation)}
                  onOpenReplies={onOpenReplies ? () => openReplies(annotation) : undefined}
                  onEditTextBox={editTextBox ? () => editTextBox(annotation) : undefined}
                  onToggleCallout={
                    annotation.kind === "textBox"
                      ? () =>
                          setTextBoxCallout(
                            annotation,
                            annotation.callout ? null : defaultCalloutForRect(annotation.rect, page),
                          )
                      : undefined
                  }
                  onToggleCalloutArrow={
                    annotation.kind === "textBox" && annotation.callout
                      ? () =>
                          setTextBoxCallout(annotation, {
                            ...annotation.callout!,
                            arrow: !annotation.callout!.arrow,
                          })
                      : undefined
                  }
                  onTurn={
                    annotation.picture
                      ? (by) => turnTo(annotation, (annotation.picture?.angle ?? 0) + by)
                      : undefined
                  }
                  onDelete={() => remove(annotation)}
                  onKeyDown={keys(annotation, area)}
                />
              )
            )}
          </Fragment>
        );
      })}
      {inlineTarget && inlineTextBox && (
        <InlineTextEditor
          key={
            inlineTarget.kind === "add"
              ? `add-${inlineTarget.page}-${inlineTarget.rect.x0}-${inlineTarget.rect.y0}`
              : `edit-${inlineTarget.page}-${inlineTarget.annotation.id}`
          }
          onHandle={inlineTextBox.setEditor}
          mode={inlineTarget.kind}
          initialRect={inlineTarget.kind === "add" ? inlineTarget.rect : inlineTarget.annotation.rect}
          hideRect={inlineTarget.kind === "edit" ? inlineTarget.annotation.rect : undefined}
          page={page}
          pageIndex={index}
          rotation={rotation}
          contractRotation={contractRotation}
          box={box}
          scale={scale}
          doc={doc}
          renderer={renderer}
          fonts={inlineTarget.fonts}
          start={inlineTarget.kind === "edit" ? inlineTarget.start : undefined}
          lastFamily={inlineTextBox.lastFamily}
          clickClient={inlineTarget.kind === "edit" ? inlineTarget.clickClient : undefined}
          onRefreshFonts={api?.getFonts}
          onPrepareProbe={prepareProbe}
          onCommit={inlineTextBox.onSave}
          onCancel={inlineTextBox.onCancel}
          onUnmountFlush={(draft) => {
            void inlineTextBox.onSave(draft, { restoreFocus: false });
          }}
        />
      )}
    </div>
  );
}

type SelectedTextBoxToolbarProps = {
  annotation: PageAnnotation;
  doc: DocumentId;
  pageIndex: number;
  area: Box;
  boxWidth: number;
  api: AnnotationsApi;
  allowed: boolean;
  onEditTextBox?: () => void;
  onToggleCallout: () => void;
  onToggleCalloutArrow?: () => void;
  onDelete: () => void;
  onOpenReplies?: () => void;
  onApply: (edit: Edit) => void;
  onProblem?: (text: string) => void;
  onRelease: () => void;
  onFallbackKeys: (event: KeyboardEvent) => void;
};

/**
 * Floating formatting toolbar shown when an existing text box is selected (not actively typing).
 * Style changes (size, color, align) send a single `setTextBox` with `model: null` without
 * re-reading fonts; font/variant changes prepare and send a single `setTextBox` (#719).
 */
function SelectedTextBoxToolbar({
  annotation,
  doc,
  pageIndex,
  area,
  boxWidth,
  api,
  allowed,
  onEditTextBox,
  onToggleCallout,
  onToggleCalloutArrow,
  onDelete,
  onOpenReplies,
  onApply,
  onProblem,
  onRelease,
  onFallbackKeys,
}: SelectedTextBoxToolbarProps) {
  const [loaded, setLoaded] = useState<{ doc: DocumentId; id: AnnotationId; info: TextBoxInfo } | null>(null);
  const [fonts, setFonts] = useState<readonly FontInfo[]>([]);
  const [sizeDraft, setSizeDraft] = useState<string | null>(null);
  const [note, setNote] = useState<string | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let current = true;
    void Promise.all([api.getTextBox!(doc, pageIndex, annotation.id), api.getFonts!()]).then(
      ([info, list]) => {
        if (!current) return;
        setLoaded({ doc, id: annotation.id, info });
        setFonts(list);
        setSizeDraft(null);
        setProblem(null);
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, [api, doc, pageIndex, annotation.id]);

  const info = loaded && loaded.doc === doc && loaded.id === annotation.id ? loaded.info : null;
  const own = info ? fontNamed(fonts, info.font) : undefined;
  const family = own?.family ?? "";
  const bold = own?.bold ?? false;
  const italic = own?.italic ?? false;
  const style: TextBoxStyle = info?.style ?? {
    size: DEFAULT_TEXT_SIZE,
    color: TEXT_COLORS[0].rgb,
    align: "left",
  };
  const sizeValue = sizeDraft ?? String(style.size);

  const applyStyle = (nextStyle: TextBoxStyle) => {
    if (!allowed || !info) return;
    setProblem(null);
    onApply({
      kind: "setTextBox",
      page: pageIndex,
      annotation: annotation.id,
      model: null,
      style: nextStyle,
    });
  };

  const applyFont = async (nextFont: FontInfo) => {
    if (!allowed || !info || !api.prepareTextBox) return;
    setBusy(true);
    setProblem(null);
    try {
      const prepared = await api.prepareTextBox(doc, info.text, nextFont.id);
      if (prepared.viewOnly) onProblem?.(t.textBoxViewOnly(nextFont.name));
      onApply({
        kind: "setTextBox",
        page: pageIndex,
        annotation: annotation.id,
        model: prepared.model,
        style,
      });
    } catch (error) {
      const code = errorCodeOf(error);
      setProblem(code === "limitExceeded" ? strings.pages.saveFirst : (strings.error.messages[code] ?? e.failed));
    } finally {
      setBusy(false);
    }
  };

  const chooseFamily = (nextFamily: string) => {
    if (nextFamily === "") return;
    const settled = settleVariant(fonts, nextFamily, bold, italic);
    if (!settled) return;
    setNote(
      bold && !settled.bold
        ? e.noBold(nextFamily)
        : italic && !settled.italic
          ? e.noItalic(nextFamily)
          : null,
    );
    void applyFont(settled.font);
  };

  const toggleVariant = (what: "bold" | "italic") => {
    if (family === "") return;
    const nextBold = what === "bold" ? !bold : bold;
    const nextItalic = what === "italic" ? !italic : italic;
    const found = variantOf(fonts, family, nextBold, nextItalic);
    if (!found) {
      setNote(what === "bold" ? e.noBold(family) : e.noItalic(family));
      return;
    }
    setNote(null);
    void applyFont(found);
  };

  const commitSize = () => {
    if (sizeDraft === null || !info) return;
    const points = Number(sizeDraft);
    if (!sizeAllowed(points)) {
      setProblem(e.sizeRange(LIMITS.minTextBoxSize, LIMITS.maxTextBoxSize));
      return;
    }
    setSizeDraft(null);
    if (points !== info.style.size) {
      applyStyle({ ...style, size: points });
    }
  };

  const refreshFonts = () => {
    if (!api.getFonts) return;
    void api.getFonts().then(
      (list) => setFonts(list),
      () => {},
    );
  };

  const statusNotes: string[] = [];
  if (note) statusNotes.push(note);
  if (info?.overflow) statusNotes.push(e.overflow);

  const toolbarTop =
    area.top >= SELECTED_TOOLBAR_HEIGHT_PX + 8
      ? area.top - SELECTED_TOOLBAR_HEIGHT_PX - 8
      : area.top + area.height + 8;
  const toolbarMaxWidth = Math.min(440, Math.max(240, boxWidth));
  const toolbarLeft = Math.max(0, Math.min(area.left, Math.max(0, boxWidth - toolbarMaxWidth)));

  return (
    <TextBoxToolbar
      label={annotationLabel(annotation)}
      top={toolbarTop}
      left={toolbarLeft}
      maxWidth={toolbarMaxWidth}
      fonts={fonts}
      family={family}
      missingFontName={info && !own ? info.font : undefined}
      bold={bold}
      italic={italic}
      sizeValue={sizeValue}
      color={style.color}
      align={style.align}
      disabled={!allowed || busy || info === null}
      disabledReason={!allowed ? t.notAllowed : undefined}
      onRefreshFonts={refreshFonts}
      onFamilyChange={chooseFamily}
      onToggleBold={() => toggleVariant("bold")}
      onToggleItalic={() => toggleVariant("italic")}
      onSizeChange={(value) => {
        setSizeDraft(value);
        setProblem(null);
      }}
      onSizeCommit={commitSize}
      onColorChange={(color: Rgb) => applyStyle({ ...style, color })}
      onAlignChange={(align: TextAlign) => applyStyle({ ...style, align })}
      onEdit={onEditTextBox}
      hasCallout={Boolean(annotation.callout)}
      calloutArrow={annotation.callout?.arrow ?? true}
      onToggleCallout={onToggleCallout}
      onToggleCalloutArrow={onToggleCalloutArrow}
      onDelete={onDelete}
      replyCount={annotation.replies?.length ?? 0}
      onOpenReplies={onOpenReplies}
      statusNotes={statusNotes}
      problem={problem}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          onRelease();
          return;
        }
        // Editing keys inside the size input or font select must stay in the control, never
        // moving or deleting the selected text box.
        if (event.target instanceof HTMLInputElement || event.target instanceof HTMLSelectElement) {
          event.stopPropagation();
          return;
        }
        onFallbackKeys(event);
      }}
    />
  );
}

type AnnotationToolbarProps = {
  annotation: PageAnnotation;
  top: number;
  left: number;
  allowed: boolean;
  onColor: (color: HighlightColor) => void;
  onShapeColor?: (color: InkColor) => void;
  onShapeWidth?: (width: InkWidth) => void;
  onShapeCloudy?: (cloudy: boolean) => void;
  onEditNote: () => void;
  onOpenReplies?: () => void;
  onEditTextBox?: () => void;
  onToggleCallout?: () => void;
  onToggleCalloutArrow?: () => void;
  /** Turns the picture by so many degrees (B3-01); given only for a picture stamp. */
  onTurn?: (by: number) => void;
  onDelete: () => void;
  onKeyDown: (event: KeyboardEvent) => void;
};

function AnnotationToolbar({
  annotation,
  top,
  left,
  allowed,
  onColor,
  onShapeColor,
  onShapeWidth,
  onShapeCloudy,
  onEditNote,
  onOpenReplies,
  onEditTextBox,
  onToggleCallout,
  onToggleCalloutArrow,
  onTurn,
  onDelete,
  onKeyDown,
}: AnnotationToolbarProps) {
  const why = allowed ? undefined : t.notAllowed;
  const replyCount = annotation.replies?.length ?? 0;
  const isShape =
    annotation.kind === "rectangle" ||
    annotation.kind === "ellipse" ||
    annotation.kind === "line" ||
    annotation.kind === "arrow" ||
    annotation.kind === "polygon" ||
    annotation.kind === "polyLine";
  return (
    <div
      role="toolbar"
      aria-label={annotationLabel(annotation)}
      className="pointer-events-auto absolute flex max-w-[300px] items-center gap-1 rounded-md border bg-popover p-1 text-sm text-popover-foreground shadow-md"
      style={{ top, left }}
      // A press here is not a press on the page: no text selection starts, nothing is chosen.
      onMouseDown={(event) => event.stopPropagation()}
      onClick={(event) => event.stopPropagation()}
      onKeyDown={onKeyDown}
    >
      {(annotation.kind === "highlight" ||
        annotation.kind === "underline" ||
        annotation.kind === "strikeOut" ||
        annotation.kind === "squiggly") &&
        HIGHLIGHT_COLORS.map((color) => (
          <button
            key={color}
            type="button"
            aria-label={t.colors[color]}
            aria-pressed={annotation.color === color}
            title={why ?? t.colors[color]}
            disabled={!allowed}
            className="size-6 rounded-full border border-black/20 outline-offset-1 focus-visible:outline-2 focus-visible:outline-primary disabled:opacity-50 aria-pressed:ring-2 aria-pressed:ring-primary"
            style={{ backgroundColor: SWATCH[color] }}
            onClick={() => onColor(color)}
          />
        ))}
      {isShape && (
        <>
          {INK_COLORS.map((color) => (
            <button
              key={color}
              type="button"
              aria-label={t.inkColors[color]}
              aria-pressed={annotation.shapeColor === color}
              title={why ?? t.inkColors[color]}
              disabled={!allowed}
              className="size-6 rounded-full border border-black/20 outline-offset-1 focus-visible:outline-2 focus-visible:outline-primary disabled:opacity-50 aria-pressed:ring-2 aria-pressed:ring-primary"
              style={{ backgroundColor: INK_SWATCH[color] }}
              onClick={() => onShapeColor?.(color)}
            />
          ))}
          <DropdownMenu>
            <DropdownMenuTrigger
              render={
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={t.shapeStyle}
                  title={why ?? t.shapeStyle}
                  disabled={!allowed}
                >
                  <ChevronDown />
                </Button>
              }
            />
            <DropdownMenuContent align="end" className="w-32">
              <DropdownMenuGroup>
                <DropdownMenuRadioGroup
                  value={annotation.shapeWidth ?? "medium"}
                  onValueChange={(val) => onShapeWidth?.(val as InkWidth)}
                >
                  {INK_WIDTHS.map((width) => (
                    <DropdownMenuRadioItem key={width} value={width}>
                      {t.inkWidths[width]}
                    </DropdownMenuRadioItem>
                  ))}
                </DropdownMenuRadioGroup>
              </DropdownMenuGroup>
            </DropdownMenuContent>
          </DropdownMenu>
          {onShapeCloudy && (
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={t.cloudy}
              aria-pressed={annotation.shapeCloudy}
              title={why ?? t.cloudy}
              disabled={!allowed}
              className="aria-pressed:bg-accent"
              onClick={() => onShapeCloudy(!annotation.shapeCloudy)}
            >
              <Cloud />
            </Button>
          )}
        </>
      )}
      {annotation.kind === "note" && (
        <>
          <span className="min-w-0 truncate px-1" title={annotation.text ?? undefined}>
            {annotation.text ?? t.kind.note}
          </span>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t.editNote}
            title={why ?? t.editNote}
            disabled={!allowed && replyCount === 0}
            onClick={onEditNote}
          >
            <Pencil />
          </Button>
        </>
      )}
      {annotation.kind === "textBox" && (
        <>
          <span className="min-w-0 truncate px-1" title={annotation.text ?? undefined}>
            {annotation.text ?? (annotation.callout ? t.kind.callout : t.kind.textBox)}
          </span>
          {onToggleCallout && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              aria-pressed={Boolean(annotation.callout)}
              title={why ?? (annotation.callout ? t.removeCallout : t.addCallout)}
              disabled={!allowed}
              onClick={onToggleCallout}
              className="h-7 px-2 text-xs aria-pressed:bg-accent"
            >
              {annotation.callout ? t.removeCallout : t.addCallout}
            </Button>
          )}
          {annotation.callout && onToggleCalloutArrow && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              aria-pressed={annotation.callout.arrow}
              title={why ?? t.calloutArrow}
              disabled={!allowed}
              onClick={onToggleCalloutArrow}
              className="h-7 px-2 text-xs aria-pressed:bg-accent"
            >
              {t.calloutArrow}
            </Button>
          )}
          {onEditTextBox && (
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={t.editTextBox}
              title={why ?? t.editTextBox}
              disabled={!allowed}
              onClick={onEditTextBox}
            >
              <Pencil />
            </Button>
          )}
        </>
      )}
      {(annotation.kind === "ink" ||
        annotation.kind === "stamp" ||
        annotation.kind === "symbol" ||
        annotation.kind === "redaction" ||
        annotation.kind === "other") && (
        <span className="px-1">{annotationLabel(annotation)}</span>
      )}
      {onTurn && (
        <>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t.turnLeft}
            title={why ?? t.turnLeft}
            disabled={!allowed}
            onClick={() => onTurn(-TURN_STEP_DEGREES)}
          >
            <RotateCcw />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t.turnRight}
            title={why ?? t.turnRight}
            disabled={!allowed}
            onClick={() => onTurn(TURN_STEP_DEGREES)}
          >
            <RotateCw />
          </Button>
        </>
      )}
      {annotation.kind !== "redaction" &&
        annotation.kind !== "other" &&
        (onOpenReplies || annotation.kind === "note") &&
        (allowed || replyCount > 0) && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            aria-label={t.replies.openThread(replyCount)}
            title={t.replies.openThread(replyCount)}
            onClick={annotation.kind === "note" ? onEditNote : onOpenReplies}
            className="h-7 gap-1 px-1.5 text-xs"
          >
            <MessageSquare className="size-3.5" />
            {replyCount > 0 && <span>{replyCount}</span>}
          </Button>
        )}
      <Button
        variant="ghost"
        size="icon-sm"
        aria-label={
          replyCount > 0
            ? t.deleteWithReplies(replyCount)
            : t.delete
        }
        title={
          why ??
          (replyCount > 0
            ? t.deleteWithReplies(replyCount)
            : t.delete)
        }
        disabled={!allowed}
        onClick={onDelete}
      >
        <Trash2 />
      </Button>
    </div>
  );
}
