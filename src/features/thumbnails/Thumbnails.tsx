import { editFailure } from "@/features/saving/messages";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type PointerEvent,
} from "react";

import { FileLock2 } from "lucide-react";

import {
  ContextMenu,
  ContextMenuContent,
  ContextMenuGroup,
  ContextMenuItem,
  ContextMenuLabel,
  ContextMenuSeparator,
  ContextMenuShortcut,
  ContextMenuTrigger,
} from "@/components/ui/context-menu";
import type { PageSize } from "@/features/shell/model";
import {
  ITEM_GAP,
  layoutThumbs,
  scrollToShow,
  visibleThumbs,
  type ThumbBox,
  type ThumbLayout,
} from "@/features/thumbnails/layout";
import { insertFailureMessage } from "@/features/thumbnails/insertFailure";
import { CropPagesDialog } from "@/features/thumbnails/CropPagesDialog";
import { MovePagesDialog } from "@/features/thumbnails/MovePagesDialog";
import { PageLabelsDialog } from "@/features/thumbnails/PageLabelsDialog";
import {
  extendTo,
  movesNothing,
  NO_SELECTION,
  selectAll,
  selectionAfter,
  type PageEdit,
  selectOnly,
  toggle,
  within,
  type Selection,
} from "@/features/thumbnails/selection";
import { CSS_PX_PER_PT, renderScale } from "@/features/viewer/layout";
import { drawRaster, errorCodeOf, type PageRenderer, type RenderJob } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type { DocumentId, Edit } from "@/ipc/generated/contract";

const t = strings.pages;

/** Saving some pages as a file of their own (B2-06): the thumbnails only say which. */
export type SavePages = {
  /** The author allows copying the content, and the document is not encrypted. */
  allowed: boolean;
  /** Opens what asks where to save them; `pages` are 0-based and in order. */
  open: (pages: number[]) => void;
};

/** Page management in the thumbnails (B2-05). */
export type PageEditing = {
  /** The document's author allows assembling or changing it (MVP-19). */
  allowed: boolean;
  /** The document's author allows modifying the document (for crop, B6-04, and labels, #1007). */
  cropAllowed?: boolean;
  /** Applies `edit` to the document shown; resolves once the document has it. */
  apply: (edit: Edit) => Promise<void>;
  /**
   * Takes the pages of another file, which the user chooses (the shell asks, and the password if
   * the file needs one), into the document from page `at` (0-based) on (B2-06). Resolves how many
   * pages came in; `null` if the user closed a dialog. Not offered without it.
   */
  insertFrom?: (at: number) => Promise<number | null>;
  /**
   * Scans pages from a WIA scanner and inserts them into the document from page `at` (0-based) on
   * (B7-07, #689, ADR 0031). Resolves how many pages came in; `null` if canceled.
   */
  insertFromScanner?: (at: number) => Promise<number | null>;
  /**
   * Replaces the contiguous range of `count` pages starting at `first` (0-based) with the chosen
   * pages of another file (B6-05). Resolves how many pages came in; `null` if canceled.
   */
  replace?: (first: number, count: number) => Promise<number | null>;
};

type ThumbnailsProps = {
  pages: PageSize[];
  pageLabels?: string[];
  /** Without a document id or renderer (demo data), thumbnails stay blank. */
  doc?: DocumentId;
  renderer?: PageRenderer;
  currentPage: number;
  onJumpToPage: (page: number) => void;
  /** Page management; without it (demo data) pages can only be looked at. */
  editing?: PageEditing;
  /** Saving the selected pages as a file of their own (B2-06); not offered without it. */
  savePages?: SavePages;
  /**
   * A sensitive document (B3-05, B3-10): no thumbnail is rendered, so none of its pages is drawn
   * small or kept; each is a blank page with an icon. Going to, selecting and moving pages work.
   */
  sensitive?: boolean;
  /** Delay before a thumbnail that came into view asks for a render; tests pass 0. */
  requestDelayMs?: number;
  /**
   * Whether the thumbnails are shown (not hidden in another tab, #513).
   * When false (tab hidden), measurements and scroll adjustments are skipped.
   */
  shown?: boolean;
  /** Incremented when view-only state (such as layer visibility, #442) changes without a new `doc`. */
  renderVersion?: number;
};

/** Like the pages: thumbnails that only flash by while scrolling are never rendered. */
const REQUEST_DELAY_MS = 100;

/** How far the pointer moves before pressing a thumbnail becomes dragging it. */
const DRAG_THRESHOLD_PX = 6;
/** Near the list's top or bottom edge, dragging scrolls the list this much per pointer move. */
const DRAG_SCROLL_EDGE_PX = 32;
const DRAG_SCROLL_STEP_PX = 24;

/** A press on a thumbnail, and once it moved far enough, where its pages would go. */
type Drag = { pointerId: number; page: number; x: number; y: number; before: number | null };

/** Where a drop at `y` (list coordinates) puts pages: before the first thumbnail below it. */
function dropBefore(layout: ThumbLayout, y: number): number {
  const index = layout.boxes.findIndex((box) => y < box.top + box.height / 2);
  return index === -1 ? layout.boxes.length : index;
}

/**
 * Page thumbnails (MVP-18): a virtualized list, rendered small by the worker once a thumbnail
 * has been in view for a moment. Clicking one goes to its page; the page being read is marked
 * and kept in view. Up and down arrows move between thumbnails, Enter goes to one.
 *
 * Page management (B2-05): Ctrl and Shift select several; the context menu turns, deletes and
 * inserts pages and moves them to a page number; dragging moves them; Delete deletes them.
 *
 * A sensitive document's thumbnails are never rendered (B3-10).
 */
export function Thumbnails({
  pages,
  pageLabels,
  doc,
  renderer,
  currentPage,
  onJumpToPage,
  editing,
  savePages,
  sensitive = false,
  requestDelayMs = REQUEST_DELAY_MS,
  shown = true,
  renderVersion = 0,
}: ThumbnailsProps) {
  const scroller = useRef<HTMLDivElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 0 });
  /** A thumbnail to move the focus to once it is rendered. */
  const [focusing, setFocusing] = useState<number | null>(null);
  /** The thumbnail the list's Tab stop is on. */
  const [active, setActive] = useState(Math.max(currentPage - 1, 0));
  const [selection, setSelection] = useState<Selection>(NO_SELECTION);
  /** An edit on its way: the next waits, as its pages are counted on this one's result. */
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [moveOpen, setMoveOpen] = useState(false);
  const [cropOpen, setCropOpen] = useState(false);
  const [labelsOpen, setLabelsOpen] = useState(false);
  /** The document whose own labels turned out to be unreadable: shown as none, yet to be removed. */
  const [unreadableLabels, setUnreadableLabels] = useState<DocumentId | null>(null);
  const [drag, setDrag] = useState<Drag | null>(null);
  /** The click that ends a drag selects nothing. */
  const dragged = useRef(false);
  const layout = useMemo(() => layoutThumbs(pages), [pages]);
  const count = pages.length;

  const shownRef = useRef(shown);
  useLayoutEffect(() => {
    shownRef.current = shown;
  });

  const wasShown = useRef(shown);
  const lastScrollTop = useRef<number | null>(null);

  // Deleted pages leave the selection.
  const kept = within(selection, count);
  if (kept !== selection) setSelection(kept);
  if (active >= count && count > 0) setActive(count - 1);

  useEffect(() => {
    const element = scroller.current;
    if (!element) return;
    // Before layout (and in tests) the list has no height yet; assume the window's.
    const update = () => {
      if (!shownRef.current) return;
      lastScrollTop.current = element.scrollTop;
      setView({ top: element.scrollTop, height: element.clientHeight || window.innerHeight });
    };
    update();
    element.addEventListener("scroll", update, { passive: true });
    const observer = typeof ResizeObserver === "undefined" ? null : new ResizeObserver(update);
    observer?.observe(element);
    return () => {
      element.removeEventListener("scroll", update);
      observer?.disconnect();
    };
  }, []);

  // The page being read stays in view; when hidden, adjustments are skipped and restored on switch back.
  useLayoutEffect(() => {
    if (!shown) {
      wasShown.current = false;
      return;
    }
    const element = scroller.current;
    if (!element) return;
    if (!wasShown.current) {
      if (lastScrollTop.current !== null && element.scrollTop !== lastScrollTop.current) {
        element.scrollTop = lastScrollTop.current;
      }
    }
    wasShown.current = true;
    const top = scrollToShow(layout, currentPage - 1, element.scrollTop, element.clientHeight || window.innerHeight);
    if (top !== element.scrollTop) {
      element.scrollTop = top;
      lastScrollTop.current = top;
    }
  }, [layout, currentPage, shown]);

  const range = visibleThumbs(layout, view.top, view.height);

  useEffect(() => {
    if (focusing === null) return;
    const option = scroller.current?.querySelector<HTMLElement>(`[data-index="${focusing}"]`);
    if (!option) return;
    option.focus();
    setFocusing(null);
  }, [focusing, range.first, range.last]);

  /** Scrolls thumbnail `index` into view and moves the focus there. */
  const focusThumb = (index: number) => {
    const element = scroller.current;
    if (!element) return;
    element.scrollTop = scrollToShow(layout, index, element.scrollTop, element.clientHeight || window.innerHeight);
    lastScrollTop.current = element.scrollTop;
    setView({ top: element.scrollTop, height: element.clientHeight || window.innerHeight });
    setActive(index);
    setFocusing(index);
  };

  const canEdit = editing !== undefined && editing.allowed && !busy && doc !== undefined;
  const selected = selection.pages;
  const allSelected = selected.length >= count;

  const apply = (edit: PageEdit) => {
    if (!editing || !canEdit) return;
    setBusy(true);
    setMessage(null);
    editing.apply(edit).then(
      () => {
        setBusy(false);
        setSelection(selectionAfter(edit));
      },
      (error: unknown) => {
        setBusy(false);
        // Too many unsaved changes to keep (B2-05, B2-13): saving makes room.
        const unreadable = errorCodeOf(error) === "corrupted" && edit.kind === "setPageLabels";
        if (unreadable) setUnreadableLabels(doc);
        setMessage(unreadable ? t.labels.damaged : editFailure(error, t.failed));
      },
    );
  };

  /** Takes the pages of a file the user chooses into the document from page `at` on (B2-06). */
  const takePages = (at: number) => {
    if (!editing?.insertFrom || !canEdit) return;
    setBusy(true);
    setMessage(null);
    editing.insertFrom(at).then(
      (inserted) => {
        setBusy(false);
        // The pages that came in are the ones selected, as for a blank page.
        if (inserted) setSelection({ pages: Array.from({ length: inserted }, (_, index) => at + index), anchor: at });
      },
      (error: unknown) => {
        setBusy(false);
        setMessage(insertFailureMessage(error));
      },
    );
  };

  /** Scans pages from a WIA scanner and inserts them from page `at` on (B7-07, #689). */
  const takeScannedPages = (at: number) => {
    if (!editing?.insertFromScanner || !canEdit) return;
    setBusy(true);
    setMessage(null);
    editing.insertFromScanner(at).then(
      (inserted) => {
        setBusy(false);
        if (inserted) setSelection({ pages: Array.from({ length: inserted }, (_, index) => at + index), anchor: at });
      },
      (error: unknown) => {
        setBusy(false);
        setMessage(insertFailureMessage(error));
      },
    );
  };

  /** Replaces selected contiguous pages with pages of a file chosen by the user (B6-05, #590). */
  const replaceSelectedPages = () => {
    if (!editing?.replace || !canEdit || selected.length === 0) return;
    const sorted = [...selected].sort((a, b) => a - b);
    const contiguous = sorted.every((page, idx) => idx === 0 || page === sorted[idx - 1]! + 1);
    if (!contiguous) {
      setMessage(strings.pages.replaceOnlyContiguous);
      return;
    }
    const first = sorted[0]!;
    const count = sorted.length;
    setBusy(true);
    setMessage(null);
    editing.replace(first, count).then(
      (inserted) => {
        setBusy(false);
        if (inserted !== null) {
          setSelection({ pages: Array.from({ length: inserted }, (_, index) => first + index), anchor: first });
        }
      },
      (error: unknown) => {
        setBusy(false);
        setMessage(insertFailureMessage(error));
      },
    );
  };

  /** Deletes `targets` (the selected pages), unless that would leave none. */
  const deletePages = (targets: number[] = selected) => {
    if (!canEdit || targets.length === 0) return;
    if (targets.length >= count) {
      setMessage(t.keepOne);
      return;
    }
    apply({ kind: "deletePages", pages: targets });
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const index = Number((event.target as HTMLElement).dataset.index);
    if (Number.isNaN(index)) return;
    const moveFocus = (to: number) => {
      if (to < 0 || to >= count) return;
      event.preventDefault();
      if (event.shiftKey) {
        setSelection((current) => extendTo(current.anchor === null ? selectOnly(index) : current, to));
      }
      focusThumb(to);
    };
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
      event.preventDefault();
      setSelection(selectAll(count));
      return;
    }
    switch (event.key) {
      case "ArrowDown":
        moveFocus(index + 1);
        break;
      case "ArrowUp":
        moveFocus(index - 1);
        break;
      case "Home":
        moveFocus(0);
        break;
      case "End":
        moveFocus(count - 1);
        break;
      case "Enter":
        event.preventDefault();
        setSelection(selectOnly(index));
        onJumpToPage(index + 1);
        break;
      case " ":
        event.preventDefault();
        setSelection((current) => toggle(current, index));
        break;
      case "Delete":
        event.preventDefault();
        // With nothing selected, the page with the focus.
        deletePages(selected.length > 0 ? selected : [index]);
        break;
      case "Escape":
        if (drag) {
          event.preventDefault();
          setDrag(null);
        }
        break;
    }
  };

  const onClick = (event: MouseEvent, index: number) => {
    if (dragged.current) {
      dragged.current = false;
      return;
    }
    setActive(index);
    if (event.ctrlKey || event.metaKey) {
      setSelection((current) => toggle(current, index));
    } else if (event.shiftKey) {
      setSelection((current) => extendTo(current, index));
    } else {
      setSelection(selectOnly(index));
      onJumpToPage(index + 1);
    }
  };

  /** Right-clicking a thumbnail outside the selection selects it alone, as the menu acts on it. */
  const onContextMenu = (index: number) => {
    setActive(index);
    if (!selected.includes(index)) setSelection(selectOnly(index));
  };

  // Dragging moves pages (pointer events: the window's own file drop takes the WebView's drag
  // and drop events).
  const onPointerDown = (event: PointerEvent, index: number) => {
    // The click after a drag lands on the list, not on a thumbnail: a new press starts afresh.
    dragged.current = false;
    if (!canEdit || event.button !== 0 || event.ctrlKey || event.shiftKey || event.metaKey) return;
    setDrag({ pointerId: event.pointerId, page: index, x: event.clientX, y: event.clientY, before: null });
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    if (!drag || event.pointerId !== drag.pointerId) return;
    if (drag.before === null) {
      if (Math.hypot(event.clientX - drag.x, event.clientY - drag.y) < DRAG_THRESHOLD_PX) return;
      event.currentTarget.setPointerCapture?.(event.pointerId);
      // Dragging a page outside the selection drags it alone.
      if (!selected.includes(drag.page)) setSelection(selectOnly(drag.page));
    }
    const element = scroller.current;
    const listTop = list.current?.getBoundingClientRect().top;
    if (!element || listTop === undefined) return;
    const bounds = element.getBoundingClientRect();
    if (event.clientY < bounds.top + DRAG_SCROLL_EDGE_PX) element.scrollTop -= DRAG_SCROLL_STEP_PX;
    else if (event.clientY > bounds.bottom - DRAG_SCROLL_EDGE_PX) element.scrollTop += DRAG_SCROLL_STEP_PX;
    setDrag({ ...drag, before: dropBefore(layout, event.clientY - listTop) });
  };

  const onPointerUp = (event: PointerEvent<HTMLDivElement>) => {
    if (!drag || event.pointerId !== drag.pointerId) return;
    setDrag(null);
    if (drag.before === null) return;
    dragged.current = true;
    const moving = selected.includes(drag.page) ? selected : [drag.page];
    if (!movesNothing(moving, drag.before)) apply({ kind: "movePages", pages: moving, before: drag.before });
  };

  const items = [];
  for (let index = range.first; index <= range.last; index++) {
    items.push(
      <Thumbnail
        key={index}
        index={index}
        label={pageLabels?.[index]}
        pageCount={pages.length}
        box={layout.boxes[index]!}
        page={pages[index]!}
        doc={doc}
        renderer={renderer}
        renderVersion={renderVersion}
        sensitive={sensitive}
        current={index === currentPage - 1}
        selected={selected.includes(index)}
        tabbable={index === active}
        delayMs={requestDelayMs}
        onClick={onClick}
        onContextMenu={onContextMenu}
        onPointerDown={onPointerDown}
      />,
    );
  }

  const dropLine =
    drag?.before !== null && drag?.before !== undefined
      ? (layout.boxes[drag.before]?.top ?? layout.totalHeight) - ITEM_GAP / 2
      : null;

  const listbox = (
    <div
      ref={list}
      role="listbox"
      aria-label={strings.sidebar.thumbnailsTab}
      aria-multiselectable="true"
      aria-busy={busy || undefined}
      className="relative"
      style={{ height: layout.totalHeight }}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={() => setDrag(null)}
    >
      {items}
      {dropLine !== null && (
        <div aria-hidden className="absolute inset-x-3 h-0.5 rounded-full bg-primary" style={{ top: dropLine - 1 }} />
      )}
    </div>
  );

  return (
    <div className="flex h-full flex-col">
      {sensitive && (
        <p role="note" className="mx-2 mb-1 rounded-md bg-muted px-2 py-1.5 text-xs text-muted-foreground">
          {strings.sidebar.thumbnailsSensitive}
        </p>
      )}
      {selected.length > 1 && (
        <p className="px-3 pt-1 text-xs text-muted-foreground">{t.selected(selected.length)}</p>
      )}
      {message && (
        <p role="alert" className="mx-2 mt-1 rounded-md bg-muted px-2 py-1.5 text-xs">
          {message}
        </p>
      )}
      <div ref={scroller} className="min-h-0 flex-1 overflow-auto" onKeyDown={onKeyDown}>
        {editing ? (
          <ContextMenu>
            <ContextMenuTrigger>{listbox}</ContextMenuTrigger>
            <ContextMenuContent>
              <ContextMenuGroup>
                {!editing.allowed && <ContextMenuLabel>{t.notAllowed}</ContextMenuLabel>}
                <ContextMenuItem
                  disabled={!canEdit || selected.length === 0}
                  onClick={() => apply({ kind: "rotatePages", pages: selected, by: "cw90" })}
                >
                  {t.rotateCw}
                </ContextMenuItem>
                <ContextMenuItem
                  disabled={!canEdit || selected.length === 0}
                  onClick={() => apply({ kind: "rotatePages", pages: selected, by: "cw270" })}
                >
                  {t.rotateCcw}
                </ContextMenuItem>
                {editing.cropAllowed !== undefined && (
                  <ContextMenuItem
                    disabled={!canEdit || !editing.cropAllowed || selected.length === 0}
                    onClick={() => setCropOpen(true)}
                  >
                    {t.cropPage}
                    {!editing.cropAllowed && (
                      <ContextMenuShortcut>{strings.permissions.notAllowed}</ContextMenuShortcut>
                    )}
                  </ContextMenuItem>
                )}
                {editing.cropAllowed !== undefined && (
                  <ContextMenuItem
                    disabled={!canEdit || !editing.cropAllowed || selected.length === 0}
                    onClick={() => setLabelsOpen(true)}
                  >
                    {t.pageLabels}
                    {!editing.cropAllowed && (
                      <ContextMenuShortcut>{strings.permissions.notAllowed}</ContextMenuShortcut>
                    )}
                  </ContextMenuItem>
                )}
                <ContextMenuItem disabled={!canEdit || selected.length === 0 || allSelected} onClick={() => deletePages()}>
                  {t.delete}
                  <ContextMenuShortcut>Delete</ContextMenuShortcut>
                </ContextMenuItem>
                <ContextMenuSeparator />
                <ContextMenuItem
                  disabled={!canEdit || selected.length === 0}
                  onClick={() => apply({ kind: "insertBlankPage", at: selected[0]!, like: selected[0]! })}
                >
                  {t.insertBefore}
                </ContextMenuItem>
                <ContextMenuItem
                  disabled={!canEdit || selected.length === 0}
                  onClick={() => apply({ kind: "insertBlankPage", at: selected.at(-1)! + 1, like: selected.at(-1)! })}
                >
                  {t.insertAfter}
                </ContextMenuItem>
                {editing.insertFrom && (
                  <>
                    <ContextMenuItem
                      disabled={!canEdit || selected.length === 0}
                      onClick={() => takePages(selected[0]!)}
                    >
                      {t.insertFileBefore}
                    </ContextMenuItem>
                    <ContextMenuItem
                      disabled={!canEdit || selected.length === 0}
                      onClick={() => takePages(selected.at(-1)! + 1)}
                    >
                      {t.insertFileAfter}
                    </ContextMenuItem>
                  </>
                )}
                {editing.insertFromScanner && (
                  <ContextMenuItem
                    disabled={!canEdit || selected.length === 0}
                    onClick={() => takeScannedPages(selected.at(-1)! + 1)}
                  >
                    {t.insertFromScanner}
                  </ContextMenuItem>
                )}
                {editing.replace && (
                  <ContextMenuItem
                    disabled={!canEdit || selected.length === 0}
                    onClick={replaceSelectedPages}
                  >
                    {t.replacePages}
                  </ContextMenuItem>
                )}
                <ContextMenuSeparator />
                <ContextMenuItem disabled={!canEdit || selected.length === 0} onClick={() => setMoveOpen(true)}>
                  {t.moveTo}
                </ContextMenuItem>
                {savePages && (
                  <>
                    <ContextMenuSeparator />
                    <ContextMenuItem
                      disabled={!savePages.allowed || selected.length === 0}
                      onClick={() => savePages.open(selected)}
                    >
                      {t.saveSelected}
                      {!savePages.allowed && (
                        <ContextMenuShortcut>{strings.permissions.notAllowed}</ContextMenuShortcut>
                      )}
                    </ContextMenuItem>
                  </>
                )}
              </ContextMenuGroup>
            </ContextMenuContent>
          </ContextMenu>
        ) : (
          listbox
        )}
      </div>
      {editing && (
        <>
          <MovePagesDialog
            open={moveOpen}
            onOpenChange={setMoveOpen}
            pageCount={count}
            moving={selected.length}
            onMove={(before) => {
              if (!movesNothing(selected, before)) apply({ kind: "movePages", pages: selected, before });
            }}
          />
          <CropPagesDialog
            open={cropOpen}
            onOpenChange={setCropOpen}
            doc={doc}
            renderer={renderer}
            sensitive={sensitive}
            pages={pages}
            selectedPages={selected}
            currentPage={currentPage}
            onCrop={(pagesToCrop, margins) => {
              apply({ kind: "cropPages", pages: pagesToCrop, margins });
            }}
          />
          <PageLabelsDialog
            open={labelsOpen}
            onOpenChange={setLabelsOpen}
            pageCount={count}
            selectedPages={selected}
            hasLabels={pageLabels !== undefined || unreadableLabels === doc}
            onLabel={(labels) => apply({ kind: "setPageLabels", ...labels })}
            onRemove={() => apply({ kind: "removePageLabels" })}
          />
        </>
      )}
    </div>
  );
}

type ThumbnailProps = {
  index: number;
  label?: string;
  pageCount: number;
  box: ThumbBox;
  page: PageSize;
  doc?: DocumentId;
  renderer?: PageRenderer;
  renderVersion: number;
  /** Not rendered: a blank page with an icon (B3-10). */
  sensitive: boolean;
  current: boolean;
  selected: boolean;
  /** The list's Tab stop. */
  tabbable: boolean;
  delayMs: number;
  onClick: (event: MouseEvent, index: number) => void;
  onContextMenu: (index: number) => void;
  onPointerDown: (event: PointerEvent, index: number) => void;
};

function Thumbnail({
  index,
  label,
  pageCount,
  box,
  page,
  doc,
  renderer,
  renderVersion,
  sensitive,
  current,
  selected,
  tabbable,
  delayMs,
  onClick,
  onContextMenu,
  onPointerDown,
}: ThumbnailProps) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [failed, setFailed] = useState(false);

  const hasCustomLabel = label !== undefined && label !== String(index + 1);
  const displayText = hasCustomLabel
    ? strings.canvas.pageLabelWithPhysical(label, index + 1, pageCount)
    : String(index + 1);
  const ariaLabel = hasCustomLabel
    ? strings.canvas.pageWithLabel(label, index + 1, pageCount)
    : strings.canvas.page(index + 1);

  // React 19 ref callback cleanup: when React unmounts the canvas, zero its surface immediately.
  const setCanvasRef = useCallback((canvas: HTMLCanvasElement | null) => {
    canvasRef.current = canvas;
    return () => {
      if (canvas) {
        canvas.width = 0;
        canvas.height = 0;
      }
    };
  }, []);

  useEffect(() => {
    if (sensitive || !renderer || doc === undefined) return;
    // Sharp on the screen: as many device pixels as the thumbnail covers.
    const scale = renderScale(box.width / (page.widthPt * CSS_PX_PER_PT), window.devicePixelRatio);
    let job: RenderJob | null = null;
    const start = () => {
      job = renderer.render({ doc, pageIndex: index, scale, rotation: "none" });
      job.result.then(
        (raster) => drawRaster(canvasRef.current, raster),
        (error: unknown) => {
          const code = errorCodeOf(error);
          if (code !== "cancelled" && code !== "unknownDocument") setFailed(true);
        },
      );
    };
    const timer = delayMs > 0 ? window.setTimeout(start, delayMs) : undefined;
    if (timer === undefined) start();
    return () => {
      window.clearTimeout(timer);
      (job as RenderJob | null)?.cancel();
    };
  }, [sensitive, renderer, doc, index, box.width, page.widthPt, delayMs, renderVersion]);

  return (
    <div
      role="option"
      data-index={index}
      aria-label={ariaLabel}
      aria-selected={selected}
      aria-current={current ? "page" : undefined}
      tabIndex={tabbable ? 0 : -1}
      title={failed ? strings.canvas.pageRenderFailed : undefined}
      className="group absolute inset-x-2 flex cursor-default flex-col items-center rounded-md py-1 outline-none select-none focus-visible:outline-2 focus-visible:outline-primary aria-selected:bg-primary/15"
      style={{ top: box.top - 4 }}
      onClick={(event) => onClick(event, index)}
      onContextMenu={() => onContextMenu(index)}
      onPointerDown={(event) => onPointerDown(event, index)}
    >
      <div
        className="rounded-sm bg-white shadow-sm ring-1 ring-black/10 group-hover:ring-2 group-hover:ring-primary/50 group-aria-[current=page]:ring-3 group-aria-[current=page]:ring-primary"
        style={{ width: box.width, height: box.height }}
      >
        {sensitive ? (
          <div aria-hidden className="flex size-full items-center justify-center text-muted-foreground">
            <FileLock2 className="size-8" />
          </div>
        ) : (
          <canvas ref={setCanvasRef} aria-hidden className="size-full rounded-sm" />
        )}
      </div>
      <span aria-hidden className="mt-1 text-xs text-muted-foreground text-center px-1 truncate max-w-full">
        {displayText}
      </span>
    </div>
  );
}
