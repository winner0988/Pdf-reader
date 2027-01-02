import {
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type Ref,
  type RefObject,
} from "react";
import { flushSync } from "react-dom";

import { Button } from "@/components/ui/button";
import { cn } from "@/lib/utils";
import type { PageSize, Rotation, Zoom } from "@/features/shell/model";
import {
  adjacentRow,
  anchorAt,
  boxToPage,
  contentWidth,
  currentPageAt,
  currentRowAt,
  fitsWidth,
  layoutPages,
  pageLeft,
  pageNear,
  rectToBox,
  renderScale,
  rotateAnchor,
  rowEndScrollTop,
  rowForPage,
  scrollForAnchor,
  scrollTopFor,
  singleRowLayout,
  visibleRange,
  zoomFactor,
  type Layout,
  type PageBox,
  type PageLayoutMode,
  type Viewport,
  type ViewportPoint,
} from "@/features/viewer/layout";
import { annotationAt } from "@/features/annotations/model";
import { PageAnnotations, type InlineTextBoxSession } from "@/features/annotations/PageAnnotations";
import type { InlineTextEditorHandle } from "@/features/annotations/InlineTextEditor";
import { PageEditableLines, type EditableLinesSession } from "@/features/editText/PageEditableLines";
import { PageRecognisedWords } from "@/features/ocr/PageRecognisedWords";
import { PageDrawing } from "@/features/annotations/PageDrawing";
import { linkRectAt, pictureRectAt, redactionRectAt, stampRectAt, symbolRectAt, type Tool } from "@/features/annotations/tools";
import type { AnnotationsApi, AnnotationSource } from "@/features/annotations/source";
import { DetectedFieldsOverlay } from "@/features/forms/DetectedFields";
import { PageEditableFields, type FormEditSession } from "@/features/forms/PageEditableFields";
import { PageFields } from "@/features/forms/PageFields";
import type { FieldScripts } from "@/features/forms/useFormScripts";
import { useFieldDrafts } from "@/features/forms/fieldDrafts";
import type { FormSource } from "@/features/forms/source";
import { linkHoverText } from "@/features/links/text";
import type { LinkSource } from "@/features/links/source";
import { hasSelectedText, selectionQuads, type TextSelection } from "@/features/text/model";
import type { TextSource } from "@/features/text/source";
import { useTextSelection, type PagePoint } from "@/features/text/useTextSelection";
import {
  pageOverlay,
  quadPoints,
  revealScroll,
  type Highlight,
  type Highlights,
  type PageOverlay,
} from "@/features/viewer/highlights";
import {
  covers,
  detailBaseScale,
  detailRegion,
  rasterSize,
  visiblePart,
  type BoxRect,
  type RasterSize,
} from "@/features/viewer/detail";
import { drawRaster, errorCodeOf, type PageRenderer, type RenderJob } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type {
  AnnotationId,
  DocumentId,
  Edit,
  HighlightMark,
  LinkId,
  PageAnnotation,
  PageLink,
  PageText,
  Point,
  RasterRegion,
  RecognisedWord,
  RecognisedWordsPage,
  Rect,
  Rotation as ContractRotation,
} from "@/ipc/generated/contract";

export type RecognisedWordsSession = {
  getWords: (doc: DocumentId, pageIndex: number) => Promise<RecognisedWordsPage>;
  onPageStatus: (doc: DocumentId, pageIndex: number, result: RecognisedWordsPage | null) => void;
  onCommitWord: (pageIndex: number, word: RecognisedWord, text: string) => Promise<string | null>;
  editingWord: { page: number; wordId: number } | null;
  onEditingWordChange: (target: { page: number; wordId: number } | null) => void;
  onRegisterEditor?: (handle: InlineTextEditorHandle | null) => void;
};

export type DocumentViewHandle = {
  /** Scrolls so that the 1-based `page` is at the top. */
  scrollToPage(page: number): void;
  /** Scrolls to a specific location (page and optional scrollTop). */
  scrollToLocation(location: { page: number; scrollTop?: number }): void;
  /** Scrolls so that a search hit is a third of the way down the view. */
  revealHit(hit: Highlight): void;
  /** Whether any text is selected (MVP-15). */
  hasSelection(): boolean;
  /** Current text selection range (for Read Aloud, B6-14), or null when nothing is selected. */
  selection(): TextSelection | null;
  /** The selected text, or null when nothing is selected. */
  selectedText(): Promise<string | null>;
  /** Where the selected text is on each page, for the highlighter (B2-07); none when nothing is selected. */
  highlightMarks(): Promise<HighlightMark[]>;
  /** The page under a pointer (client coordinates) and the point on it (page space); null off the pages. */
  pageAt(clientX: number, clientY: number): { page: number; point: Point } | null;
  /** Chooses an annotation, setting it as chosen and focusing its outline once loaded (B4-06). */
  chooseAnnotation(target: { page: number; id: AnnotationId }): void;
  /** Center of the currently visible part of `pageIndex` in page space (for keyboard field creation, #687). */
  visiblePageCenter(pageIndex: number): Point | null;
};

type DocumentViewProps = {
  pages: PageSize[];
  zoom: Zoom;
  rotation: Rotation;
  /** The scrolling element the pages live in. */
  scrollContainer: RefObject<HTMLElement | null>;
  /** Without a document id or renderer (demo data), pages stay placeholders. */
  doc?: DocumentId;
  renderer?: PageRenderer;
  onCurrentPageChange?: (page: number) => void;
  /** The zoom actually shown, in percent (tells fit modes apart from their result). */
  onEffectiveZoomChange?: (percent: number) => void;
  /** Ctrl+wheel asks for one zoom step in (1) or out (-1), anchored at the cursor. */
  onZoomStep?: (direction: 1 | -1) => void;
  /** Search hits drawn over the pages. */
  highlights?: Highlights;
  /** Spoken word highlight for Read Aloud (B6-14, #599), drawn without stealing focus. */
  spokenHighlight?: Highlight | null;
  /** Where the pages' links come from; without it (demo data) pages have no links. */
  links?: LinkSource;
  /** The pointer or focus is on a link (its description), or left it (null). */
  onLinkHover?: (text: string | null) => void;
  onLinkActivate?: (link: PageLink) => void;
  /** Where the pages' text comes from (MVP-15); without it (demo data) no text can be selected. */
  text?: TextSource;
  /** Some text became selected (true), or nothing is selected any more (false). */
  onSelectionChange?: (selected: boolean) => void;
  /** The user tried to select text on a page that has none: a scanned page needs OCR. */
  onNoText?: () => void;
  /**
   * How many times each page's text was recognised since the document opened (B2-10): a page
   * whose count changed asks for its text again. Pages not listed have the count 0.
   */
  textVersions?: ReadonlyMap<number, number>;
  /** A page's text arrived, and whether it was recognised from the page's picture (B2-10). */
  onRecognised?: (pageIndex: number, recognised: boolean) => void;
  /** Where the pages' annotations come from (B2-07); without it (demo data) none are shown. */
  annotations?: AnnotationSource;
  /** Optional text-box commands for inline editing and the selected text box floating toolbar. */
  annotationsApi?: AnnotationsApi;
  /** Changes an annotation (B2-07); without it (the author does not allow it) none can be changed. */
  onAnnotationEdit?: (edit: Edit) => void;
  /** Where the pages' form fields come from (B2-09); without it (demo data) pages have none. */
  forms?: FormSource;
  /** Stays the same through edits, changes when a different file opens. */
  session?: number;
  /** A form edit can get ahead of the document on screen. */
  latest?: () => { doc: DocumentId } | undefined;
  /** Changes the document for a field the user filled in; rejects if it could not. Without it the fields are only shown. */
  onFieldEdit?: (edit: Edit, started?: (doc: DocumentId) => void) => Promise<boolean | void>;
  /** The form's scripts (#908, ADR 0021). */
  fieldScripts?: FieldScripts;
  /** The user entered a field that has scripts: they are not run. */
  onFieldScript?: () => void;
  /** Per-tab values typed into password fields: kept only in the input box, never saved (#864). */
  passwordFieldValues?: ReadonlyMap<number, string>;
  /** Whether "Clear form" cleared password field inputs in this tab (#864). */
  passwordFieldsCleared?: boolean;
  /** Updates a password field's tab-local input value (#864). */
  onPasswordFieldChange?: (field: number, value: string) => void;
  /** The user entered a password field: its value will not be saved to the file (#864). */
  onFieldPassword?: () => void;
  /** Asks for a note's new text (and its replies). */
  onEditNote?: (page: number, annotation: PageAnnotation) => void;
  /** Opens the reply thread dialog for any annotation (B5-08). */
  onOpenReplies?: (page: number, annotation: PageAnnotation) => void;
  /** Starts editing a text box inline on the page (B2-30, #719). */
  onEditTextBox?: (page: number, annotation: PageAnnotation, clickClient?: { x: number; y: number }) => void;
  /** The text box tool was used on a page: where (page space), to start typing inline. */
  onNewTextBox?: (page: number, at: Point) => void;
  /** Active inline text box editor session, when one is open. */
  inlineTextBox?: InlineTextBoxSession;
  /** Active `3 Tr` word correction session (B7-12, #749), when open. */
  recognisedWords?: RecognisedWordsSession;
  /** "Edit text" (B7-13, #750), while it is on: the lines of each page shown, to edit one. */
  editableLines?: EditableLinesSession;
  /** Shows a status-bar hint (e.g. a view-only font notice from the floating toolbar). */
  onAnnotationProblem?: (text: string) => void;
  /** A new link is placed or dragged on a page (Issue #588, B6-03). */
  onNewLink?: (page: number, rect: Rect) => void;
  /** Asks to edit the target of an existing link. */
  onEditLink?: (link: PageLink) => void;
  /** Asks to delete an existing link. */
  onDeleteLink?: (link: PageLink) => void;
  /**
   * What the pointer does on the pages (B2-08): draws with the pen, or puts a stamp down. Without
   * it (or without `onAnnotationEdit`) it selects text and chooses annotations.
   */
  tool?: Tool;
  /** Form Edit Mode session (B7-05, #687, ADR 0030); when active, replaces fillable PageFields. */
  formEdit?: FormEditSession;
  /** A stamp was put down: the tool is done. */
  onToolDone?: () => void;
  /** Page layout arrangement: single, twoPage, or twoPageCover. */
  layoutMode?: PageLayoutMode;
  /** Whether pages scroll continuously (true, default) or one row at a time (false). */
  continuous?: boolean;
  /** Whether the view is in the active tab; hidden tabs keep their layout and reading position without measuring (#510). */
  active?: boolean;
  /** Incremented when view-only state (such as layer visibility, #442) changes without a new `doc`. */
  renderVersion?: number;
  /** Delay before a newly mounted page asks for a render; tests pass 0. */
  requestDelayMs?: number;
  ref?: Ref<DocumentViewHandle>;
};

/** How long the render scale must stay unchanged (e.g. while resizing) before re-rendering. */
const RESCALE_DELAY_MS = 150;
/**
 * A page must stay mounted this long before it is rendered. Pages that only flash by during a
 * fast scroll never cost a render or a multi-megabyte transfer.
 */
const REQUEST_DELAY_MS = 100;
/**
 * Extra wait for pages kept around the viewport, so that the pages on screen reach the
 * first-in, first-out render queue first (large zooms take long per page).
 */
const NEARBY_EXTRA_DELAY_MS = 150;
/**
 * A page zoomed far in is drawn sharp only around the part on screen (B3-09); after scrolling
 * out of that part, the next one is asked for once the view rests this long.
 */
const DETAIL_DELAY_MS = 100;
/** Wheel distance (in pixels) for one zoom step; a mouse notch is about 100. */
const WHEEL_STEP_PX = 50;
/** Wheel distance (in pixels) past an edge to turn to the next or previous row when continuous scrolling is off. */
const WHEEL_PAGE_PX = 50;
/** Pause (in ms) between wheel events that separates distinct trackpad or mouse-wheel gestures. */
const WHEEL_GESTURE_GAP_MS = 250;
/** Pixel tolerance for edge detection at fractional display scaling. */
const EDGE_TOLERANCE_PX = 1.5;
/** How far a press may move and still be a click, not a text selection (B2-07). */
const CLICK_SLOP_PX = 4;

const UNMEASURED: Viewport = { top: 0, left: 0, width: 0, height: 0 };

const CONTRACT_ROTATION: Record<Rotation, ContractRotation> = { 0: "none", 90: "cw90", 180: "cw180", 270: "cw270" };

function measure(element: HTMLElement | null): Viewport {
  if (!element) return UNMEASURED;
  return {
    top: element.scrollTop,
    left: element.scrollLeft,
    width: element.clientWidth,
    // Before layout (and in tests) the element has no height yet; assume the window's.
    height: element.clientHeight || window.innerHeight,
  };
}

/** Moves the scroll position (outside the component, which must not mutate what it is given). */
function scrollElement(element: HTMLElement, position: { top: number; left?: number }) {
  element.scrollTop = position.top;
  if (position.left !== undefined) element.scrollLeft = position.left;
}

function resolveLocationScrollTop(
  targetLayout: Layout,
  page: number,
  scrollTop: number | undefined,
  viewportHeight: number,
  continuous: boolean,
): number {
  if (scrollTop === undefined) {
    return continuous ? scrollTopFor(targetLayout, page) : 0;
  }
  if (!continuous) {
    const maxTop = rowEndScrollTop(targetLayout, viewportHeight);
    return scrollTop >= 0 && scrollTop <= maxTop + 1 ? Math.min(scrollTop, maxTop) : 0;
  }
  const rowForTarget = rowForPage(targetLayout, page - 1);
  const rowForScroll = currentRowAt(targetLayout, { top: scrollTop, height: viewportHeight });
  return rowForScroll === rowForTarget ? scrollTop : scrollTopFor(targetLayout, page);
}

/** What the view looked like at the last commit, to keep the reading position when it changes. */
type Snapshot = {
  pages: PageSize[];
  rotation: Rotation;
  factor: number;
  layout: Layout;
  viewportWidth: number;
  width: number;
  layoutMode: PageLayoutMode;
  continuous: boolean;
  activeRow: number;
};

/**
 * Virtualized pages: the content has the full document size, but only pages near the viewport
 * are mounted and rendered (docs/architecture/rendering.md). Zooming and rotating keep the
 * place under the anchor (the cursor for Ctrl+wheel, otherwise the viewport center) in place.
 */
export function DocumentView({
  pages,
  zoom,
  rotation,
  layoutMode = "single",
  continuous = true,
  scrollContainer,
  active = true,
  doc,
  renderer,
  onCurrentPageChange,
  onEffectiveZoomChange,
  onZoomStep,
  highlights,
  spokenHighlight,
  links,
  onLinkHover,
  onLinkActivate,
  text,
  onSelectionChange,
  onNoText,
  textVersions,
  onRecognised,
  annotations,
  annotationsApi,
  onAnnotationEdit,
  onEditNote,
  onOpenReplies,
  onEditTextBox,
  onNewTextBox,
  inlineTextBox,
  recognisedWords,
  editableLines,
  onAnnotationProblem,
  onNewLink,
  onEditLink,
  onDeleteLink,
  tool,
  onToolDone,
  formEdit,
  forms,
  session,
  latest,
  onFieldEdit,
  fieldScripts,
  onFieldScript,
  passwordFieldValues,
  passwordFieldsCleared,
  onPasswordFieldChange,
  onFieldPassword,
  renderVersion = 0,
  requestDelayMs = REQUEST_DELAY_MS,
  ref,
}: DocumentViewProps) {
  const fieldDrafts = useFieldDrafts(session, doc, latest);
  // Measured after the first commit: measuring during render would see the container before
  // siblings such as the sidebar take their space, and the first renders would use the wrong
  // scale. No page mounts until the viewport is known. (A layout effect would run before the
  // parent's ref to the container is attached.)
  const [measured, setMeasured] = useState<Viewport | null>(null);
  const viewport = measured ?? UNMEASURED;
  /** Where the next zoom is anchored (the Ctrl+wheel cursor); null means the viewport center. */
  const [zoomPoint, setZoomPoint] = useState<ViewportPoint | null>(null);
  /** The layout the scroll position in `measured` refers to. */
  const [base, setBase] = useState<Snapshot | null>(null);
  /** A scroll position to move the scroll bar to (a new object for every move). */
  const [scrollIntent, setScrollIntent] = useState<{ top: number; left: number } | null>(null);
  /** The target page when jumped to via scrollToPage, scrollToLocation, or revealHit. */
  const [jumped, setJumped] = useState<{ page: number; arrived: boolean } | null>(null);
  /** 0-based row shown when `continuous` is false. */
  const [activeRow, setActiveRow] = useState(0);
  /** Pending explicit jump (scrollToPage / scrollToLocation) in case layout props change in the same commit. */
  const [explicitJump, setExplicitJump] = useState<
    { kind: "page"; page: number } | { kind: "location"; page: number; scrollTop?: number } | null
  >(null);
  const zoomStep = useRef(onZoomStep);
  useEffect(() => {
    zoomStep.current = onZoomStep;
  });

  const activeRef = useRef(active);
  useLayoutEffect(() => {
    activeRef.current = active;
  });

  const lastMeasuredRef = useRef<Viewport | null>(null);
  useLayoutEffect(() => {
    if (measured !== null && active) {
      lastMeasuredRef.current = measured;
    }
  }, [measured, active]);

  const wasActive = useRef(active);
  useLayoutEffect(() => {
    if (!wasActive.current && active) {
      const element = scrollContainer.current;
      if (element) {
        const last = lastMeasuredRef.current;
        if (last && (element.scrollTop !== last.top || element.scrollLeft !== last.left)) {
          scrollElement(element, { top: last.top, left: last.left });
        }
      }
    }
    wasActive.current = active;
  }, [active, scrollContainer]);

  const factor = zoomFactor(zoom, pages, rotation, viewport, layoutMode);
  const fullLayout = useMemo(() => layoutPages(pages, rotation, factor, layoutMode), [pages, rotation, factor, layoutMode]);
  const clampedRow = Math.min(Math.max(activeRow, 0), Math.max(fullLayout.rows.length - 1, 0));

  // Keep the reading position: when the layout changes for the same document (zoom, rotation,
  // layoutMode, continuous toggle, or viewport resize), the place under the anchor must stay put.
  // Explicit row turns (`activeRow` changes) do not trigger anchor preservation.
  const preserveInputsChanged =
    base !== null &&
    base.pages === pages &&
    (base.rotation !== rotation ||
      base.factor !== factor ||
      base.layoutMode !== layoutMode ||
      base.continuous !== continuous ||
      base.viewportWidth !== viewport.width);

  let effectiveRow = clampedRow;
  let anchored: { top: number; left: number } | null = null;
  if (measured && base && preserveInputsChanged) {
    const jump = explicitJump;
    if (
      jump &&
      (base.continuous !== continuous ||
        base.layoutMode !== layoutMode ||
        base.rotation !== rotation ||
        base.factor !== factor)
    ) {
      const targetRow = rowForPage(fullLayout, jump.page - 1);
      if (!continuous) effectiveRow = targetRow;
      const nextLayout = continuous ? fullLayout : singleRowLayout(fullLayout, effectiveRow, layoutMode);
      const top = resolveLocationScrollTop(
        nextLayout,
        jump.page,
        jump.kind === "location" ? jump.scrollTop : undefined,
        measured.height,
        continuous,
      );
      anchored = { top, left: measured.left };
    } else {
      const point = zoomPoint ?? { x: measured.width / 2, y: measured.height / 2 };
      const anchor = anchorAt(base.layout, base.width, measured, point);
      if (!continuous && (base.continuous !== continuous || base.layoutMode !== layoutMode)) {
        const fallbackPage = currentPageAt(base.layout, measured, jumped?.page);
        const anchorPageIndex = anchor ? anchor.pageIndex : Math.max(0, fallbackPage - 1);
        effectiveRow = rowForPage(fullLayout, anchorPageIndex);
      }
      const nextLayout = continuous ? fullLayout : singleRowLayout(fullLayout, effectiveRow, layoutMode);
      const nextWidth = contentWidth(nextLayout, viewport.width);
      if (anchor) {
        anchored = scrollForAnchor(
          nextLayout,
          nextWidth,
          rotateAnchor(anchor, base.rotation, rotation),
          point,
          measured,
        );
      }
    }
  }

  const layout = useMemo(
    () => (continuous ? fullLayout : singleRowLayout(fullLayout, effectiveRow, layoutMode)),
    [continuous, fullLayout, effectiveRow, layoutMode],
  );
  const width = contentWidth(layout, viewport.width);

  const shown = anchored ? { ...viewport, ...anchored } : viewport;
  const range = measured ? visibleRange(layout, shown) : { first: 0, last: -1 };
  const onScreen = measured ? visibleRange(layout, shown, 0) : { first: 0, last: -1 };
  const jumpedRow = jumped !== null ? rowForPage(fullLayout, jumped.page - 1) : null;
  const currentRow = continuous ? currentRowAt(fullLayout, shown) : effectiveRow;
  if (jumped !== null) {
    if (jumpedRow === currentRow) {
      if (!jumped.arrived) {
        setJumped({ page: jumped.page, arrived: true });
      }
    } else if (jumped.arrived) {
      setJumped(null);
    }
  }
  const activeJumpedPage = jumped !== null && jumpedRow === currentRow ? jumped.page : null;
  const currentPage = currentPageAt(layout, shown, activeJumpedPage ?? undefined);

  if (explicitJump !== null) {
    setExplicitJump(null);
  }
  if (effectiveRow !== activeRow) {
    setActiveRow(effectiveRow);
  }
  if (
    measured !== null &&
    (base === null || preserveInputsChanged || base.pages !== pages || base.activeRow !== effectiveRow)
  ) {
    setBase({
      pages,
      rotation,
      factor,
      layout,
      viewportWidth: viewport.width,
      width,
      layoutMode,
      continuous,
      activeRow: effectiveRow,
    });
    setZoomPoint(null);
    if (anchored) {
      // Our copy of the scroll position changes now; the scroll event arrives later, and another
      // zoom step may come first.
      setMeasured({ ...measured, ...anchored });
      setScrollIntent(anchored);
    }
  }
  useLayoutEffect(() => {
    const element = scrollContainer.current;
    if (scrollIntent && element) scrollElement(element, scrollIntent);
  }, [scrollIntent, scrollContainer]);

  const navStateRef = useRef({
    continuous,
    fullLayout,
    layout,
    activeRow: effectiveRow,
    viewport,
    layoutMode,
    pageCount: pages.length,
  });
  useLayoutEffect(() => {
    navStateRef.current = {
      continuous,
      fullLayout,
      layout,
      activeRow: effectiveRow,
      viewport,
      layoutMode,
      pageCount: pages.length,
    };
  });

  useEffect(() => {
    const element = scrollContainer.current;
    if (!element) return;
    const update = () => {
      if (!activeRef.current) return;
      setMeasured(measure(element));
    };
    update();
    let wheel = 0;
    type WheelGesture = {
      lastTime: number;
      dir: 1 | -1;
      eligible: boolean;
      accum: number;
      turned: boolean;
    };
    let gesture: WheelGesture | null = null;

    const goToRow = (targetRow: number, edge: "top" | "bottom", preferredPage?: number) => {
      const state = navStateRef.current;
      if (state.continuous || state.fullLayout.rows.length === 0) return false;
      const clamped = Math.min(Math.max(targetRow, 0), state.fullLayout.rows.length - 1);
      if (clamped === state.activeRow) return false;
      const nextLayout = singleRowLayout(state.fullLayout, clamped, state.layoutMode);
      const currentViewport = measure(element);
      const top = edge === "top" ? 0 : rowEndScrollTop(nextLayout, currentViewport.height);
      const row = nextLayout.rows[0]!;
      const targetPage =
        preferredPage ?? (edge === "bottom" ? row.firstPageIndex + row.pageCount : row.firstPageIndex + 1);
      navStateRef.current = { ...state, activeRow: clamped, layout: nextLayout };
      setActiveRow(clamped);
      setJumped({ page: targetPage, arrived: false });
      scrollElement(element, { top });
      setScrollIntent({ top, left: currentViewport.left });
      setMeasured({ ...currentViewport, top });
      return true;
    };

    const onWheel = (event: WheelEvent) => {
      if (!activeRef.current) return;
      if (event.ctrlKey) {
        // Ours, not the WebView's page zoom.
        event.preventDefault();
        wheel += event.deltaMode === WheelEvent.DOM_DELTA_PIXEL ? event.deltaY : event.deltaY * WHEEL_STEP_PX;
        if (Math.abs(wheel) < WHEEL_STEP_PX) return;
        const rect = element.getBoundingClientRect();
        setZoomPoint({ x: event.clientX - rect.left, y: event.clientY - rect.top });
        zoomStep.current?.(wheel < 0 ? 1 : -1);
        wheel = 0;
        return;
      }
      const state = navStateRef.current;
      if (state.continuous) return;
      if (event.shiftKey || event.altKey || event.metaKey) return;

      const currentViewport = measure(element);
      const scaleFactor =
        event.deltaMode === WheelEvent.DOM_DELTA_PIXEL
          ? 1
          : event.deltaMode === WheelEvent.DOM_DELTA_LINE
            ? WHEEL_STEP_PX
            : currentViewport.height || 800;
      const dy = event.deltaY * scaleFactor;
      const dx = event.deltaX * scaleFactor;
      if (dy === 0 || Math.abs(dx) > Math.abs(dy)) return;

      const dir: 1 | -1 = dy > 0 ? 1 : -1;
      const now = Date.now();
      const maxTop = rowEndScrollTop(state.layout, currentViewport.height);
      const atEdge = dir === 1 ? currentViewport.top >= maxTop - EDGE_TOLERANCE_PX : currentViewport.top <= EDGE_TOLERANCE_PX;

      if (gesture === null || now - gesture.lastTime > WHEEL_GESTURE_GAP_MS) {
        gesture = {
          lastTime: now,
          dir,
          eligible: atEdge,
          accum: 0,
          turned: false,
        };
      } else {
        gesture.lastTime = now;
      }

      if (gesture.turned) {
        // One gesture turns at most one row: swallow trailing trackpad inertia.
        event.preventDefault();
        return;
      }
      if (!gesture.eligible || dir !== gesture.dir) return;
      if (!atEdge) {
        gesture.eligible = false;
        return;
      }

      gesture.accum += dy;
      if (Math.abs(gesture.accum) >= WHEEL_PAGE_PX) {
        const targetRow = adjacentRow(state.fullLayout, state.activeRow, dir);
        if (goToRow(targetRow, dir === 1 ? "top" : "bottom")) {
          gesture.turned = true;
          gesture.accum = 0;
          event.preventDefault();
        }
      }
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (!activeRef.current || navStateRef.current.continuous) return;
      if (event.defaultPrevented || event.isComposing || event.ctrlKey || event.altKey || event.metaKey) return;

      const target = event.target;
      const inScroller = target instanceof Node && element.contains(target);
      const onBody = target === document.body || target === document.documentElement;
      if (!inScroller && !onBody) return;
      if (onBody && document.querySelector('[role="dialog"], [role="alertdialog"], [role="menu"]') !== null) return;
      if (
        target instanceof Element &&
        target.closest(
          "button, input, textarea, select, [contenteditable], [data-annotation], [role='menuitem'], [role='menuitemradio'], [role='menuitemcheckbox'], [role='option'], [role='treeitem']",
        )
      ) {
        return;
      }

      const state = navStateRef.current;
      const currentViewport = measure(element);
      const maxTop = rowEndScrollTop(state.layout, currentViewport.height);
      const maxLeft = Math.max(contentWidth(state.layout, currentViewport.width) - currentViewport.width, 0);
      const pageStep = Math.max(currentViewport.height - 40, 40);
      const arrowStep = 40;

      const scrollVertical = (nextTop: number) => {
        scrollElement(element, { top: nextTop });
        setScrollIntent({ top: nextTop, left: currentViewport.left });
        setMeasured((prev) => (prev ? { ...prev, top: nextTop } : { ...currentViewport, top: nextTop }));
      };
      const scrollHorizontal = (nextLeft: number) => {
        scrollElement(element, { top: currentViewport.top, left: nextLeft });
        setScrollIntent({ top: currentViewport.top, left: nextLeft });
        setMeasured((prev) => (prev ? { ...prev, left: nextLeft } : { ...currentViewport, left: nextLeft }));
      };

      switch (event.key) {
        case "PageDown":
        case " ":
          if (event.key === " " && event.shiftKey) {
            event.preventDefault();
            if (currentViewport.top > EDGE_TOLERANCE_PX) {
              scrollVertical(Math.max(currentViewport.top - pageStep, 0));
            } else {
              goToRow(adjacentRow(state.fullLayout, state.activeRow, -1), "bottom");
            }
            break;
          }
          if (event.key === "PageDown" && event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.top < maxTop - EDGE_TOLERANCE_PX) {
            scrollVertical(Math.min(currentViewport.top + pageStep, maxTop));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, 1), "top");
          }
          break;
        case "PageUp":
          if (event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.top > EDGE_TOLERANCE_PX) {
            scrollVertical(Math.max(currentViewport.top - pageStep, 0));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, -1), "bottom");
          }
          break;
        case "ArrowDown":
          if (event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.top < maxTop - EDGE_TOLERANCE_PX) {
            scrollVertical(Math.min(currentViewport.top + arrowStep, maxTop));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, 1), "top");
          }
          break;
        case "ArrowUp":
          if (event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.top > EDGE_TOLERANCE_PX) {
            scrollVertical(Math.max(currentViewport.top - arrowStep, 0));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, -1), "bottom");
          }
          break;
        case "ArrowRight":
          if (event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.left < maxLeft - EDGE_TOLERANCE_PX) {
            scrollHorizontal(Math.min(currentViewport.left + arrowStep, maxLeft));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, 1), "top");
          }
          break;
        case "ArrowLeft":
          if (event.shiftKey) return;
          event.preventDefault();
          if (currentViewport.left > EDGE_TOLERANCE_PX) {
            scrollHorizontal(Math.max(currentViewport.left - arrowStep, 0));
          } else {
            goToRow(adjacentRow(state.fullLayout, state.activeRow, -1), "bottom");
          }
          break;
        case "Home":
          if (event.shiftKey) return;
          event.preventDefault();
          if (!goToRow(0, "top", 1) && currentViewport.top > 0) {
            scrollVertical(0);
          }
          break;
        case "End": {
          if (event.shiftKey) return;
          event.preventDefault();
          const lastRow = Math.max(state.fullLayout.rows.length - 1, 0);
          if (!goToRow(lastRow, "bottom", state.pageCount) && currentViewport.top < maxTop) {
            scrollVertical(maxTop);
          }
          break;
        }
      }
    };

    element.addEventListener("scroll", update, { passive: true });
    element.addEventListener("wheel", onWheel, { passive: false });
    window.addEventListener("keydown", onKeyDown);
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    observer?.observe(element);
    return () => {
      element.removeEventListener("scroll", update);
      element.removeEventListener("wheel", onWheel);
      window.removeEventListener("keydown", onKeyDown);
      observer?.disconnect();
    };
  }, [scrollContainer]);

  const rootRef = useRef<HTMLDivElement>(null);
  /** The page nearest to a pointer, and where the pointer is in that page's space. */
  const locate = (clientX: number, clientY: number): PagePoint | null => {
    const root = rootRef.current;
    if (!root) return null;
    const bounds = root.getBoundingClientRect();
    const x = clientX - bounds.left;
    const y = clientY - bounds.top;
    const index = pageNear(layout, y, x, width);
    if (index === null) return null;
    const box = layout.boxes[index]!;
    const left = pageLeft(box, width);
    return {
      page: index,
      inside: x >= left && x <= left + box.width && y >= box.top && y <= box.top + box.height,
      point: boxToPage({ x: x - left, y: y - box.top }, pages[index]!, rotation, box),
    };
  };
  const textSelection = useTextSelection({ doc, source: text, locate, scrollContainer, onNoText });
  const { selection } = textSelection;
  const selectionRef = useRef(selection);
  useEffect(() => {
    selectionRef.current = selection;
  });

  // The chosen annotation (B2-07). A click (a press that did not move, so not selecting text) on
  // an annotation chooses it, anywhere else lets it go.
  const [chosen, setChosen] = useState<{ page: number; id: AnnotationId } | null>(null);
  const pressed = useRef<{ x: number; y: number } | null>(null);
  const chooseAt = (event: ReactMouseEvent<HTMLDivElement>) => {
    const from = pressed.current;
    pressed.current = null;
    if (formEdit?.active) {
      if (
        from &&
        Math.hypot(event.clientX - from.x, event.clientY - from.y) <= CLICK_SLOP_PX &&
        !(event.target instanceof Element && event.target.closest("[data-editable-field], [data-field-handles], [data-form-place-page]"))
      ) {
        formEdit.onSelect(null);
      }
      return;
    }
    if (!annotations || doc === undefined || !from) return;
    if (Math.hypot(event.clientX - from.x, event.clientY - from.y) > CLICK_SLOP_PX) return;
    // Links, the page's own buttons and the form's fields keep their clicks.
    if (event.target instanceof Element && event.target.closest("button, input, textarea, select")) return;
    const at = locate(event.clientX, event.clientY);
    const found = at?.inside ? annotationAt(annotations.loaded(doc, at.page) ?? [], at.point) : null;
    setChosen(at && found ? { page: at.page, id: found.id } : null);
    if (tool?.kind === "link") {
      setSelectedLink(null);
    }
  };
  const editAtDoubleClick = (event: ReactMouseEvent<HTMLDivElement>) => {
    if (tool || !annotations || doc === undefined || !onEditTextBox) return;
    if (event.target instanceof Element && event.target.closest("button, input, textarea, select")) return;
    const at = locate(event.clientX, event.clientY);
    const found = at?.inside ? annotationAt(annotations.loaded(doc, at.page) ?? [], at.point) : null;
    if (at && found?.kind === "textBox") {
      event.preventDefault();
      setChosen({ page: at.page, id: found.id });
      onEditTextBox(at.page, found, { x: event.clientX, y: event.clientY });
    }
  };
  const [selectedLink, setSelectedLink] = useState<PageLink | null>(null);
  const selected = hasSelectedText(selection);
  const onSelection = useRef(onSelectionChange);
  useEffect(() => {
    onSelection.current = onSelectionChange;
  });
  useEffect(() => {
    onSelection.current?.(selected);
  }, [selected]);

  const onPageChange = useRef(onCurrentPageChange);
  const onZoomChange = useRef(onEffectiveZoomChange);
  const onHover = useRef(onLinkHover);
  const onActivate = useRef(onLinkActivate);
  useEffect(() => {
    onPageChange.current = onCurrentPageChange;
    onZoomChange.current = onEffectiveZoomChange;
    onHover.current = onLinkHover;
    onActivate.current = onLinkActivate;
  });
  // Stable, so that a page's links do not take a new render for a new callback.
  const hoverLink = useCallback((text: string | null) => onHover.current?.(text), []);
  const activateLink = useCallback((link: PageLink) => onActivate.current?.(link), []);
  useEffect(() => {
    onPageChange.current?.(currentPage);
  }, [currentPage]);
  useEffect(() => {
    if (measured) onZoomChange.current?.(Math.round(factor * 100));
  }, [factor, measured]);

  // A page asked for before the view knew its size (a document that just opened at a page,
  // B3-21): shown once it does, when the layout has its real size.
  const pendingPage = useRef<number | null>(null);
  const pendingLocation = useRef<{ page: number; scrollTop?: number } | null>(null);
  const unmeasured = measured === null;
  useEffect(() => {
    const element = scrollContainer.current;
    if (unmeasured || !element) return;
    if (pendingLocation.current !== null) {
      const { page, scrollTop } = pendingLocation.current;
      const targetRow = rowForPage(fullLayout, page - 1);
      const targetLayout = continuous ? fullLayout : singleRowLayout(fullLayout, targetRow, layoutMode);
      const top = resolveLocationScrollTop(targetLayout, page, scrollTop, viewport.height, continuous);
      if (!continuous) setActiveRow(targetRow);
      scrollElement(element, { top });
      setScrollIntent({ top, left: viewport.left });
      setMeasured((prev) => (prev ? { ...prev, top } : null));
      pendingLocation.current = null;
    } else if (pendingPage.current !== null) {
      const page = pendingPage.current;
      const targetRow = rowForPage(fullLayout, page - 1);
      const targetLayout = continuous ? fullLayout : singleRowLayout(fullLayout, targetRow, layoutMode);
      const top = continuous ? scrollTopFor(targetLayout, page) : 0;
      if (!continuous) setActiveRow(targetRow);
      scrollElement(element, { top });
      setScrollIntent({ top, left: viewport.left });
      setMeasured((prev) => (prev ? { ...prev, top } : null));
      pendingPage.current = null;
    }
  }, [unmeasured, fullLayout, continuous, layoutMode, viewport.height, viewport.left, scrollContainer]);

  useImperativeHandle(
    ref,
    () => ({
      scrollToPage(page) {
        const element = scrollContainer.current;
        if (!element) return;
        setJumped({ page, arrived: false });
        setExplicitJump({ kind: "page", page });
        if (unmeasured) {
          pendingPage.current = page;
        } else {
          const targetRow = rowForPage(fullLayout, page - 1);
          const targetLayout = continuous ? fullLayout : singleRowLayout(fullLayout, targetRow, layoutMode);
          const top = continuous ? scrollTopFor(targetLayout, page) : 0;
          if (!continuous) setActiveRow(targetRow);
          scrollElement(element, { top });
          setScrollIntent({ top, left: viewport.left });
          setMeasured((prev) => (prev ? { ...prev, top } : null));
        }
      },
      scrollToLocation(location) {
        const element = scrollContainer.current;
        if (!element) return;
        setJumped({ page: location.page, arrived: false });
        setExplicitJump({ kind: "location", page: location.page, scrollTop: location.scrollTop });
        if (unmeasured) {
          pendingLocation.current = location;
        } else {
          const targetRow = rowForPage(fullLayout, location.page - 1);
          const targetLayout = continuous ? fullLayout : singleRowLayout(fullLayout, targetRow, layoutMode);
          const top = resolveLocationScrollTop(targetLayout, location.page, location.scrollTop, viewport.height, continuous);
          if (!continuous) setActiveRow(targetRow);
          scrollElement(element, { top });
          setScrollIntent({ top, left: viewport.left });
          setMeasured((prev) => (prev ? { ...prev, top } : null));
        }
      },
      revealHit(hit) {
        const element = scrollContainer.current;
        if (!element) return;
        const targetRow = rowForPage(fullLayout, hit.pageIndex);
        const targetLayout = continuous ? fullLayout : singleRowLayout(fullLayout, targetRow, layoutMode);
        const targetWidth = contentWidth(targetLayout, viewport.width);
        const currentViewport = measure(element);
        const position = revealScroll(hit, pages, rotation, targetLayout, targetWidth, currentViewport);
        if (position) {
          const maxTop = rowEndScrollTop(targetLayout, currentViewport.height);
          const clampedTop = Math.min(Math.max(position.top, 0), maxTop);
          const nextLeft = position.left ?? currentViewport.left;
          if (!continuous) setActiveRow(targetRow);
          setJumped({ page: hit.pageIndex + 1, arrived: false });
          scrollElement(element, { top: clampedTop, left: position.left });
          setScrollIntent({ top: clampedTop, left: nextLeft });
          setMeasured((prev) => (prev ? { ...prev, top: clampedTop, left: nextLeft } : null));
        }
      },
      hasSelection: textSelection.hasSelection,
      selection: () => selectionRef.current,
      selectedText: textSelection.selectedText,
      highlightMarks: textSelection.selectedQuads,
      pageAt(clientX, clientY) {
        const at = locate(clientX, clientY);
        return at?.inside ? { page: at.page, point: at.point } : null;
      },
      chooseAnnotation(target) {
        setChosen({ page: target.page, id: target.id });
      },
      visiblePageCenter(pageIndex) {
        const page = pages[pageIndex];
        const box = layout.boxes[pageIndex];
        if (!page || !box) return null;
        const left = pageLeft(box, width);
        const vis = visiblePart(box, left, shown);
        const centerBox = vis
          ? { x: vis.left + vis.width / 2, y: vis.top + vis.height / 2 }
          : { x: box.width / 2, y: box.height / 2 };
        return boxToPage(centerBox, page, rotation, box);
      },
    }),
    // `locate` reads the layout and the view's position, both already listed.
    // eslint-disable-next-line react-hooks/exhaustive-deps
    [fullLayout, layout, width, shown, continuous, layoutMode, scrollContainer, unmeasured, pages, rotation, viewport.width, viewport.height, viewport.left, textSelection.hasSelection, textSelection.selectedText, textSelection.selectedQuads],
  );

  // The first renders use the measured scale right away. After that, a new resolution is
  // rendered only once the scale settles; meanwhile the old bitmap is stretched to the new size.
  const ratio = window.devicePixelRatio;
  const scale = renderScale(factor, ratio);
  const [settled, setSettled] = useState<{ scale: number; factor: number } | null>(null);
  const hasViewport = measured !== null;
  useEffect(() => {
    if (!hasViewport || scale === settled?.scale) return;
    const delay = settled === null ? 0 : RESCALE_DELAY_MS;
    const timer = window.setTimeout(() => setSettled({ scale, factor }), delay);
    return () => window.clearTimeout(timer);
  }, [hasViewport, scale, factor, settled]);
  const renderAt = settled?.scale ?? scale;
  const renderFactor = settled?.factor ?? factor;
  // The screen in device pixels, against which a page counts as zoomed far in (B3-09).
  const deviceRatio = Number.isFinite(ratio) && ratio > 0 ? ratio : 1;
  const screenPixels = { width: viewport.width * deviceRatio, height: viewport.height * deviceRatio };
  const contractRotation = CONTRACT_ROTATION[rotation];

  const slots = [];
  for (let index = range.first; index <= range.last; index++) {
    const box = layout.boxes[index]!;
    const left = pageLeft(box, width);
    const nearby = requestDelayMs > 0 && (index < onScreen.first || index > onScreen.last);
    const delay = nearby ? requestDelayMs + NEARBY_EXTRA_DELAY_MS : requestDelayMs;
    slots.push(
      <PageSlot
        key={index}
        index={index}
        page={pages[index]!}
        box={box}
        left={left}
        view={visiblePart(box, left, shown)}
        baseScale={detailBaseScale(pages[index]!, contractRotation, renderFactor, ratio, screenPixels)}
        overlay={highlights ? pageOverlay(highlights, index, pages[index]!, rotation, box) : null}
        spokenPolygons={
          spokenHighlight && spokenHighlight.pageIndex === index
            ? spokenHighlight.quads.map((quad) => quadPoints(quad, pages[index]!, rotation, box))
            : null
        }
        doc={doc}
        renderer={renderer}
        renderVersion={renderVersion}
        scale={renderAt}
        // While zooming, nothing new is requested: the scale is about to change again.
        paused={scale !== renderAt}
        rotation={contractRotation}
        requestDelayMs={delay}
        redrawDelayMs={nearby ? NEARBY_EXTRA_DELAY_MS : 0}
      />,
    );
    if (text && doc !== undefined) {
      slots.push(
        <PageSelection
          key={`text-${index}`}
          source={text}
          doc={doc}
          index={index}
          version={(textVersions?.get(index) ?? 0) + renderVersion * 1_000_000}
          onRecognised={onRecognised}
          page={pages[index]!}
          rotation={rotation}
          box={box}
          left={left}
          delayMs={delay}
          selection={selection}
        />,
      );
    }
    if (annotations && doc !== undefined) {
      slots.push(
        <PageAnnotations
          key={`annotations-${index}`}
          source={annotations}
          api={annotationsApi}
          doc={doc}
          index={index}
          page={pages[index]!}
          rotation={rotation}
          contractRotation={contractRotation}
          scale={renderAt}
          renderer={renderer}
          box={box}
          left={left}
          delayMs={delay}
          chosen={chosen?.page === index ? chosen.id : null}
          onChoose={(id) => setChosen(id === null ? null : { page: index, id })}
          onRelease={() => {
            setChosen(null);
            scrollContainer.current?.focus();
          }}
          onEdit={onAnnotationEdit}
          onEditNote={onEditNote}
          onOpenReplies={onOpenReplies}
          onEditTextBox={onEditTextBox}
          inlineTextBox={inlineTextBox}
          onProblem={onAnnotationProblem}
        />,
      );
    }
    if (forms && doc !== undefined) {
      if (formEdit?.active) {
        slots.push(
          <PageEditableFields
            key={`editable-fields-${index}`}
            source={forms}
            session={formEdit}
            doc={doc}
            index={index}
            page={pages[index]!}
            rotation={rotation}
            box={box}
            left={left}
            view={visiblePart(box, left, shown)}
            isCurrentPage={index === currentPage - 1}
            delayMs={delay}
          />,
        );
        if (formEdit.detected?.review.page === index) {
          slots.push(
            <DetectedFieldsOverlay
              key={`detected-fields-${index}`}
              review={formEdit.detected.review}
              busy={formEdit.detected.busy}
              onTick={formEdit.detected.onTick}
              page={pages[index]!}
              rotation={rotation}
              box={box}
              left={left}
            />,
          );
        }
      } else {
        slots.push(
          <PageFields
            drafts={fieldDrafts}
            key={`fields-${index}`}
            source={forms}
            doc={doc}
            index={index}
            page={pages[index]!}
            rotation={rotation}
            box={box}
            left={left}
            delayMs={delay}
            allowed={onFieldEdit !== undefined}
            onEdit={onFieldEdit ?? (() => Promise.reject(new Error("the fields cannot be changed")))}
            onScript={() => onFieldScript?.()}
            scripts={onFieldEdit === undefined ? undefined : fieldScripts}
            passwordValues={passwordFieldValues}
            passwordCleared={passwordFieldsCleared}
            onPasswordChange={onPasswordFieldChange}
            onPassword={onFieldPassword}
          />,
        );
      }
    }
    const isLinkTool = tool?.kind === "link";
    const pageLinksElement =
      links && doc !== undefined ? (
        <PageLinks
          key={`links-${index}`}
          source={links}
          doc={doc}
          index={index}
          page={pages[index]!}
          rotation={rotation}
          box={box}
          left={left}
          delayMs={delay}
          onHover={hoverLink}
          onActivate={activateLink}
          isLinkToolActive={isLinkTool}
          selectedLinkId={selectedLink?.id}
          onSelectLink={setSelectedLink}
          onEditLink={onEditLink}
          onDeleteLink={onDeleteLink}
        />
      ) : null;
    if (!isLinkTool && pageLinksElement) {
      slots.push(pageLinksElement);
    }
    if (recognisedWords && doc !== undefined) {
      slots.push(
        <PageRecognisedWords
          key={`recognised-${index}`}
          getWords={recognisedWords.getWords}
          doc={doc}
          index={index}
          page={pages[index]!}
          rotation={rotation}
          contractRotation={contractRotation}
          box={box}
          scale={renderAt}
          left={left}
          onPageStatus={recognisedWords.onPageStatus}
          onCommitWord={recognisedWords.onCommitWord}
          editingWordId={recognisedWords.editingWord?.page === index ? recognisedWords.editingWord.wordId : null}
          onEditingWordChange={(wordId) =>
            recognisedWords.onEditingWordChange(wordId === null ? null : { page: index, wordId })
          }
          onRegisterEditor={recognisedWords.onRegisterEditor}
        />,
      );
    }
    if (editableLines && doc !== undefined) {
      slots.push(
        <PageEditableLines
          key={`editable-lines-${index}`}
          session={editableLines}
          doc={doc}
          index={index}
          textVersion={textVersions?.get(index) ?? 0}
          page={pages[index]!}
          rotation={rotation}
          contractRotation={contractRotation}
          box={box}
          scale={renderAt}
          left={left}
        />,
      );
    }
    // The last layer, so that it gets the press before links, fields or text do.
    if (tool && (onAnnotationEdit || onNewLink) && doc !== undefined) {
      slots.push(
        <PageDrawing
          key={`drawing-${index}-${tool.kind === "shape" ? tool.shapeKind : tool.kind}`}
          tool={tool}
          index={index}
          page={pages[index]!}
          rotation={rotation}
          box={box}
          left={left}
          active={active}
          isCurrentPage={index === currentPage - 1}
          onStatus={onAnnotationProblem}
          onStroke={(page, points) => {
            if (tool.kind === "pen") {
              onAnnotationEdit?.({ kind: "addInk", page, strokes: [points], color: tool.color, width: tool.width });
            }
          }}
          onShape={(page, shape, color, width) => {
            onAnnotationEdit?.({ kind: "addShape", page, shape, color, width });
          }}
          onRect={(page, rect) => {
            if (tool.kind === "redaction") {
              onAnnotationEdit?.({ kind: "addRedaction", page, rect });
            } else if (tool.kind === "link") {
              onNewLink?.(page, rect);
            }
            onToolDone?.();
          }}
          onPlace={(page, at) => {
            if (tool.kind === "stamp") {
              onAnnotationEdit?.({ kind: "addStamp", page, rect: stampRectAt(at, pages[page]!), stamp: tool.stamp });
            } else if (tool.kind === "symbol") {
              onAnnotationEdit?.({
                kind: "addSymbol",
                page,
                rect: symbolRectAt(at, pages[page]!),
                symbol: tool.symbol,
                color: tool.color,
              });
            } else if (tool.kind === "picture") {
              onAnnotationEdit?.({
                kind: "addImageStamp",
                page,
                rect: pictureRectAt(at, pages[page]!, tool.picture),
                image: tool.picture.image,
              });
            } else if (tool.kind === "textBox") {
              // Clicking an existing text box with the text box tool enters inline edit mode on it (#719).
              const existing = annotations
                ? annotationAt(annotations.loaded(doc, page) ?? [], at)
                : null;
              if (existing?.kind === "textBox" && onEditTextBox) {
                setChosen({ page, id: existing.id });
                onEditTextBox(page, existing);
              } else {
                onNewTextBox?.(page, at);
              }
            } else if (tool.kind === "redaction") {
              onAnnotationEdit?.({ kind: "addRedaction", page, rect: redactionRectAt(at, pages[page]!) });
            } else if (tool.kind === "link") {
              onNewLink?.(page, linkRectAt(at, pages[page]!));
            } else {
              return;
            }
            onToolDone?.();
          }}
        />,
      );
    }
    if (isLinkTool && pageLinksElement) {
      slots.push(pageLinksElement);
    }
  }

  return (
    <div
      ref={rootRef}
      // Text is selected by the app (MVP-15), not the WebView: it lives in the PDF, not in the DOM.
      className="relative select-none"
      // Content that fits is exactly as wide as the viewport, whatever fraction of a pixel that is.
      style={{ width: fitsWidth(layout, viewport.width) ? "100%" : width, height: layout.totalHeight }}
      onMouseDown={(event) => {
        pressed.current = event.button === 0 ? { x: event.clientX, y: event.clientY } : null;
        textSelection.onMouseDown(event);
      }}
      onMouseMove={textSelection.onMouseMove}
      onClick={chooseAt}
      onDoubleClick={editAtDoubleClick}
    >
      {slots}
    </div>
  );
}

type SlotState =
  | { kind: "loading" }
  | { kind: "ready"; doc: DocumentId; scale: number; rotation: ContractRotation; renderVersion: number }
  | { kind: "failed"; message: string };

/** A part of a page drawn sharp over the whole page (B3-09): `region` of the raster `whole`. */
type Detail = {
  doc: DocumentId;
  scale: number;
  rotation: ContractRotation;
  renderVersion: number;
  region: RasterRegion;
  whole: RasterSize;
};

type PageSlotProps = {
  index: number;
  page: PageSize;
  box: PageBox;
  left: number;
  /** The part of the page on screen, in its box's pixels; null when none of it is. */
  view: BoxRect | null;
  doc?: DocumentId;
  renderer?: PageRenderer;
  renderVersion: number;
  scale: number;
  /**
   * For a page zoomed far in (B3-09), the scale of the whole page underneath the part drawn
   * sharp at `scale`; null when the whole page is drawn at `scale`.
   */
  baseScale: number | null;
  paused: boolean;
  rotation: ContractRotation;
  /** Wait before the first render of a newly mounted page. */
  requestDelayMs: number;
  /** Wait before a page already drawn is drawn again at a new scale or rotation. */
  redrawDelayMs: number;
  overlay: PageOverlay | null;
  spokenPolygons: string[] | null;
};

function PageSlot({
  index,
  page,
  box,
  left,
  view,
  doc,
  renderer,
  renderVersion,
  scale,
  baseScale,
  paused,
  rotation,
  requestDelayMs,
  redrawDelayMs,
  overlay,
  spokenPolygons,
}: PageSlotProps) {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  // What the canvas has in it, which is stretched until the next one comes; null after a failure.
  const drawnAt = useRef<{
    doc: DocumentId;
    scale: number;
    rotation: ContractRotation;
    renderVersion: number;
  } | null>(null);
  const [state, setState] = useState<SlotState>({ kind: "loading" });
  const [attempt, setAttempt] = useState(0);

  // Zoomed far in (B3-09): the part on screen, sharp, over the whole page. A new part is asked
  // for when the view leaves the one asked for last; it replaces the old one once drawn.
  const detailRef = useRef<HTMLCanvasElement | null>(null);

  // React 19 ref callback cleanup: when React unmounts either canvas, zero its surface immediately.
  const setCanvasRef = useCallback((canvas: HTMLCanvasElement | null) => {
    canvasRef.current = canvas;
    return () => {
      if (canvas) {
        canvas.width = 0;
        canvas.height = 0;
      }
    };
  }, []);

  const setDetailRef = useCallback((canvas: HTMLCanvasElement | null) => {
    detailRef.current = canvas;
    return () => {
      if (canvas) {
        canvas.width = 0;
        canvas.height = 0;
      }
    };
  }, []);

  // The whole page: at `scale`, or underneath the part drawn sharp at a lower one.
  const wholeAt = baseScale ?? scale;
  useEffect(() => {
    if (!renderer || doc === undefined || paused) return;
    // Already drawn so, such as at the zoom the view had before zooming in far.
    const drawn = drawnAt.current;
    if (
      drawn &&
      drawn.doc === doc &&
      drawn.scale === wholeAt &&
      drawn.rotation === rotation &&
      drawn.renderVersion === renderVersion
    ) {
      return;
    }
    let job: RenderJob | null = null;
    const start = () => {
      job = renderer.render({ doc, pageIndex: index, scale: wholeAt, rotation });
      job.result.then(
        (raster) => {
          drawRaster(canvasRef.current, raster);
          drawnAt.current = { doc, scale: wholeAt, rotation, renderVersion };
          setState({ kind: "ready", doc, scale: wholeAt, rotation, renderVersion });
        },
        (error: unknown) => {
          const code = errorCodeOf(error);
          // Cancelled: the page left the view or the view changed. Unknown document: it was closed.
          if (code === "cancelled" || code === "unknownDocument") return;
          drawnAt.current = null;
          setState({ kind: "failed", message: strings.canvas.pageRenderFailed });
        },
      );
    };
    // A page on screen is drawn again at once after zooming or turning: the delay is for pages
    // that only flash by while scrolling. A page of another document is new.
    const delay = drawn?.doc === doc ? redrawDelayMs : requestDelayMs;
    const timer = delay > 0 ? window.setTimeout(start, delay) : undefined;
    if (timer === undefined) start();
    // Leaving the rendered range, or a new scale or rotation, cancels the old request.
    return () => {
      window.clearTimeout(timer);
      (job as RenderJob | null)?.cancel();
    };
  }, [renderer, doc, index, wholeAt, paused, rotation, renderVersion, attempt, requestDelayMs, redrawDelayMs]);

  // Zoomed far in (B3-09): the part on screen, sharp, over the whole page. A new part is asked
  // for when the view leaves the one asked for last; it replaces the old one once drawn.
  const [asked, setAsked] = useState<Detail | null>(null);
  const [detail, setDetail] = useState<Detail | null>(null);
  const whole = rasterSize(page, rotation, scale);
  const onScreen = baseScale !== null && view ? detailRegion(view, box, whole, 0) : null;
  const sharpIn = (part: Detail | null) =>
    part !== null &&
    part.doc === doc &&
    part.scale === scale &&
    part.rotation === rotation &&
    part.renderVersion === renderVersion &&
    onScreen !== null &&
    covers(part.region, onScreen);
  const region = !paused && onScreen && view && !sharpIn(asked) ? detailRegion(view, box, whole) : null;
  const wanted: Detail | null =
    region && doc !== undefined ? { doc, scale, rotation, renderVersion, region, whole } : null;
  // Comparable between renders, so that only a new part restarts the wait.
  const wantedKey = wanted && JSON.stringify(wanted);
  // A part asked for at another zoom or turn is no longer wanted once the view has settled.
  const stale =
    asked !== null &&
    (asked.doc !== doc || asked.scale !== scale || asked.rotation !== rotation || asked.renderVersion !== renderVersion);
  // Right after zooming, at once; while scrolling, once the view rests.
  const scrolling = asked !== null && !stale;
  const drawnHere = state.kind === "ready" && state.doc === doc && state.renderVersion === renderVersion;
  const detailDelay = scrolling ? DETAIL_DELAY_MS : drawnHere ? 0 : requestDelayMs;
  useEffect(() => {
    if (!wantedKey) return;
    const timer = window.setTimeout(() => setAsked(JSON.parse(wantedKey) as Detail), detailDelay);
    return () => window.clearTimeout(timer);
  }, [wantedKey, detailDelay]);
  useEffect(() => {
    if (!renderer || !asked || stale) return;
    let live = true;
    const job = renderer.render({
      doc: asked.doc,
      pageIndex: index,
      scale: asked.scale,
      rotation: asked.rotation,
      region: asked.region,
    });
    job.result.then(
      (raster) => {
        if (!live) return;
        // Moved into place first, in the same task: no frame shows it where the old part was.
        flushSync(() => setDetail(asked));
        drawRaster(detailRef.current, raster);
      },
      // Failed or cancelled: the whole page underneath stays until the view leaves this part or
      // the zoom changes. Asking again at once would loop on an error that stays.
      () => {},
    );
    return () => {
      live = false;
      job.cancel();
    };
  }, [renderer, index, asked, stale]);

  const wholeSharp = drawnHere && state.scale === scale && state.rotation === rotation;
  // Shown while zoomed far in, and after zooming out until the whole page is drawn sharp.
  const shownDetail =
    detail !== null &&
    detail.doc === doc &&
    detail.rotation === rotation &&
    detail.renderVersion === renderVersion &&
    (baseScale !== null || !wholeSharp)
      ? detail
      : null;
  const sharp = !paused && (baseScale === null ? wholeSharp : sharpIn(detail));
  const percent = (part: number, of: number) => `${(part / of) * 100}%`;

  return (
    <div
      role="img"
      aria-label={strings.canvas.page(index + 1)}
      data-state={state.kind}
      data-doc={doc}
      // For measuring (scripts/perf): the part on screen is drawn at the current zoom.
      data-sharp={sharp ? "" : undefined}
      className="absolute flex items-center justify-center overflow-hidden bg-white text-sm text-neutral-400 shadow-sm ring-1 ring-black/10"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      <canvas key={attempt} ref={setCanvasRef} aria-hidden className="absolute inset-0 size-full" />
      <canvas
        ref={setDetailRef}
        aria-hidden
        data-detail
        hidden={shownDetail === null}
        className="absolute"
        style={
          shownDetail
            ? {
                left: percent(shownDetail.region.x, shownDetail.whole.width),
                top: percent(shownDetail.region.y, shownDetail.whole.height),
                width: percent(shownDetail.region.width, shownDetail.whole.width),
                height: percent(shownDetail.region.height, shownDetail.whole.height),
              }
            : undefined
        }
      />
      {overlay && (
        // Multiplied like a highlighter pen: the text under a hit stays readable.
        <svg
          aria-hidden
          data-highlights
          className="pointer-events-none absolute inset-0 size-full mix-blend-multiply"
          viewBox={`0 0 ${box.width} ${box.height}`}
          preserveAspectRatio="none"
        >
          {overlay.all.map((points, i) => (
            <polygon key={i} points={points} className="fill-yellow-300" />
          ))}
          {overlay.current.map((points, i) => (
            <polygon
              key={`current-${i}`}
              data-current
              points={points}
              className="fill-none stroke-orange-500"
              strokeWidth={2}
              strokeLinejoin="round"
            />
          ))}
        </svg>
      )}
      {spokenPolygons && spokenPolygons.length > 0 && (
        <svg
          aria-hidden
          data-read-aloud-highlight
          className="pointer-events-none absolute inset-0 size-full mix-blend-multiply"
          viewBox={`0 0 ${box.width} ${box.height}`}
          preserveAspectRatio="none"
        >
          {spokenPolygons.map((points, i) => (
            <polygon
              key={i}
              points={points}
              className="fill-primary/25 stroke-primary"
              strokeWidth={1.5}
              strokeLinejoin="round"
            />
          ))}
        </svg>
      )}
      {state.kind === "loading" && <span aria-hidden>{index + 1}</span>}
      {state.kind === "failed" && (
        <div role="alert" className="relative flex flex-col items-center gap-2 bg-white/90 p-4 text-neutral-700">
          <span>{state.message}</span>
          <Button
            size="sm"
            variant="outline"
            // The page is always white paper, whatever the theme.
            className="border-neutral-300 bg-white text-neutral-900 hover:bg-neutral-100 hover:text-neutral-900 dark:border-neutral-300 dark:bg-white dark:hover:bg-neutral-100"
            onClick={() => {
              setState({ kind: "loading" });
              setAttempt((count) => count + 1);
            }}
          >
            {strings.error.retry}
          </Button>
        </div>
      )}
    </div>
  );
}

type PageSelectionProps = {
  source: TextSource;
  doc: DocumentId;
  index: number;
  /** See `DocumentViewProps.textVersions`. */
  version: number;
  onRecognised?: (pageIndex: number, recognised: boolean) => void;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  left: number;
  delayMs: number;
  selection: TextSelection | null;
};

/**
 * A page's text (MVP-15): asked for once the page has been in view for a moment, so that the
 * pointer can select on it, and the selected part of it drawn over the page.
 */
function PageSelection({
  source,
  doc,
  index,
  version,
  onRecognised,
  page,
  rotation,
  box,
  left,
  delayMs,
  selection,
}: PageSelectionProps) {
  const [loaded, setLoaded] = useState<{ doc: DocumentId; text: PageText } | null>(null);
  // The latest, for the effect below, which must not run again for a new callback.
  const told = useRef(onRecognised);
  useEffect(() => {
    told.current = onRecognised;
  });

  useEffect(() => {
    let current = true;
    const load = () =>
      source.text(doc, index, version).then(
        (text) => {
          if (!current) return;
          setLoaded({ doc, text });
          told.current?.(index, text.recognised);
        },
        // Without its text a page only cannot be selected; the next time it is shown asks again.
        () => {},
      );
    // Like renders: pages that only flash by during a fast scroll are not asked.
    const timer = delayMs > 0 ? window.setTimeout(load, delayMs) : undefined;
    if (timer === undefined) void load();
    return () => {
      current = false;
      window.clearTimeout(timer);
    };
  }, [source, doc, index, version, delayMs]);

  const text = loaded?.doc === doc ? loaded.text : undefined;
  const quads = text && hasSelectedText(selection) ? selectionQuads(text, index, selection) : [];
  if (quads.length === 0) return null;
  return (
    <svg
      aria-hidden
      data-selection={index + 1}
      // Multiplied like the search highlights: the text under the selection stays readable.
      className="pointer-events-none absolute mix-blend-multiply"
      style={{ top: box.top, left, width: box.width, height: box.height }}
      viewBox={`0 0 ${box.width} ${box.height}`}
      preserveAspectRatio="none"
    >
      {quads.map((quad, i) => (
        <polygon key={i} points={quadPoints(quad, page, rotation, box)} className="fill-primary/35" />
      ))}
    </svg>
  );
}

type PageLinksProps = {
  source: LinkSource;
  doc: DocumentId;
  index: number;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  left: number;
  delayMs: number;
  onHover: (text: string | null) => void;
  onActivate: (link: PageLink) => void;
  isLinkToolActive?: boolean;
  selectedLinkId?: LinkId | null;
  onSelectLink?: (link: PageLink) => void;
  onEditLink?: (link: PageLink) => void;
  onDeleteLink?: (link: PageLink) => void;
};

/**
 * A page's links as transparent buttons over it (MVP-12). They sit next to the page, not inside
 * it: the page is an image to assistive technology, which would hide them. What a link does
 * when activated is up to the shell; nothing here opens anything.
 */
function PageLinks({
  source,
  doc,
  index,
  page,
  rotation,
  box,
  left,
  delayMs,
  onHover,
  onActivate,
  isLinkToolActive,
  selectedLinkId,
  onSelectLink,
  onEditLink,
  onDeleteLink,
}: PageLinksProps) {
  const [loaded, setLoaded] = useState<{ doc: DocumentId; links: PageLink[] } | null>(null);
  const hovered = useRef(false);

  useEffect(() => {
    let current = true;
    const load = () =>
      source.links(doc, index).then(
        (links) => {
          if (current) setLoaded({ doc, links });
        },
        // No links is better than an error for something that is only an aid.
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

  // A link that scrolls away under the pointer takes its status bar text with it.
  useEffect(() => {
    const state = hovered;
    return () => {
      if (state.current) onHover(null);
    };
  }, [onHover]);

  const links = loaded?.doc === doc ? loaded.links : [];
  if (links.length === 0) return null;
  const enter = (text: string) => {
    hovered.current = true;
    onHover(text);
  };
  const leave = () => {
    hovered.current = false;
    onHover(null);
  };
  return (
    <div
      data-page-links={index + 1}
      className="pointer-events-none absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {links.map((link) => {
        const area = rectToBox(link.rect, page, rotation, box);
        const text = linkHoverText(link.target);
        const isSelected =
          isLinkToolActive &&
          selectedLinkId?.pageIndex === link.id.pageIndex &&
          selectedLinkId?.index === link.id.index;
        return (
          <button
            key={link.id.index}
            type="button"
            aria-label={text}
            data-link={link.target.kind}
            data-selected={isSelected ? "" : undefined}
            className={cn(
              "pointer-events-auto absolute cursor-pointer rounded-[2px] outline-offset-1 focus-visible:outline-2 focus-visible:outline-primary",
              isLinkToolActive && "border border-blue-400/80 bg-blue-500/15 hover:bg-blue-500/25",
              isSelected && "ring-2 ring-blue-600 bg-blue-500/35 border-blue-600",
            )}
            style={{ left: area.left, top: area.top, width: area.width, height: area.height }}
            onPointerEnter={() => enter(text)}
            onPointerLeave={leave}
            onFocus={() => {
              enter(text);
              if (isLinkToolActive) onSelectLink?.(link);
            }}
            onBlur={leave}
            onClick={(e) => {
              if (isLinkToolActive) {
                e.stopPropagation();
                onSelectLink?.(link);
              } else {
                onActivate(link);
              }
            }}
            onDoubleClick={(e) => {
              if (isLinkToolActive) {
                e.stopPropagation();
                onEditLink?.(link);
              }
            }}
            onKeyDown={(e) => {
              if (isLinkToolActive) {
                if (e.key === "Delete" || e.key === "Backspace") {
                  e.preventDefault();
                  e.stopPropagation();
                  onDeleteLink?.(link);
                } else if (e.key === "Enter" || e.key === " ") {
                  e.preventDefault();
                  e.stopPropagation();
                  onEditLink?.(link);
                }
              }
            }}
          />
        );
      })}
    </div>
  );
}
