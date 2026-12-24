import { ChevronDown, ChevronRight, MessageSquare } from "lucide-react";
import { useId, useMemo, useRef, useState, type KeyboardEvent } from "react";

import { ReplyThread } from "@/features/annotations/ReplyThread";
import { formatPdfDate } from "@/features/properties/format";
import { strings } from "@/i18n";
import type {
  AnnotationId,
  AnnotationSummaryItem,
  DocumentId,
  Edit,
} from "@/ipc/generated/contract";
import { type AnnotationsListApi, tauriAnnotationsListApi } from "./listApi";
import { type AnnotationFilterKind, matchesFilter } from "./listModel";
import { useAnnotationSummary } from "./useAnnotationSummary";

export type { AnnotationFilterKind };

export type AnnotationsListPanelProps = {
  doc?: DocumentId;
  active?: boolean;
  onJumpToAnnotation?: (pageIndex: number, id: AnnotationId) => void;
  /** Document allows adding/editing/deleting replies (`/P` bit 6). */
  allowed?: boolean;
  /** Sends reply edits (addReply, setNoteText, deleteAnnotation) from the sidebar thread. */
  onEdit?: (edit: Edit) => void;
  /** Changes when display name changes in settings so `reply.editable` refreshes immediately. */
  refreshKey?: string | number;
  api?: AnnotationsListApi;
  delayMs?: number;
};

const BATCH_SIZE = 50;

/**
 * Sidebar panel listing all annotations of the document, ordered by page and reading position
 * (B4-06), with expandable reply threads underneath each annotation (B5-08, ADR 0035).
 */
export function AnnotationsListPanel({
  doc,
  active = true,
  onJumpToAnnotation,
  allowed = false,
  onEdit,
  refreshKey,
  api = tauriAnnotationsListApi,
  delayMs = 300,
}: AnnotationsListPanelProps) {
  const state = useAnnotationSummary(doc, active, api, delayMs, refreshKey);
  const [filter, setFilter] = useState<AnnotationFilterKind>("all");
  const [focusedIndex, setFocusedIndex] = useState(0);
  const [renderedCount, setRenderedCount] = useState(BATCH_SIZE);
  const [expandedKeys, setExpandedKeys] = useState<ReadonlySet<string>>(() => new Set());
  const itemRefs = useRef<(HTMLButtonElement | null)[]>([]);
  const containerRef = useRef<HTMLDivElement>(null);
  const filterSelectId = useId();

  const t = strings.annotationsList;
  const rt = strings.annotations.replies;
  const kinds = strings.annotations.kind;

  const items = useMemo(() => {
    if (state.status === "ready") return state.summary.items;
    if (state.status === "loading" && state.summary) return state.summary.items;
    return [];
  }, [state]);

  const truncated = state.status === "ready" ? state.summary.truncated : false;

  const filteredItems = useMemo(() => {
    return items.filter((item) => matchesFilter(item.kind, filter));
  }, [items, filter]);

  const visibleItems = useMemo(() => {
    return filteredItems.slice(0, renderedCount);
  }, [filteredItems, renderedCount]);

  const handleActivate = (item: AnnotationSummaryItem) => {
    onJumpToAnnotation?.(item.pageIndex, item.id);
  };

  const toggleExpanded = (key: string) => {
    setExpandedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  const handleItemKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    if (filteredItems.length === 0) return;

    let handled = true;
    switch (event.key) {
      case "ArrowDown": {
        const next = Math.min(index + 1, filteredItems.length - 1);
        if (next >= renderedCount) {
          setRenderedCount((prev) => Math.min(prev + BATCH_SIZE, filteredItems.length));
        }
        setFocusedIndex(next);
        itemRefs.current[next]?.focus();
        break;
      }
      case "ArrowUp": {
        const prev = Math.max(index - 1, 0);
        setFocusedIndex(prev);
        itemRefs.current[prev]?.focus();
        break;
      }
      case "Home": {
        setFocusedIndex(0);
        itemRefs.current[0]?.focus();
        break;
      }
      case "End": {
        const last = filteredItems.length - 1;
        setRenderedCount(filteredItems.length);
        setFocusedIndex(last);
        setTimeout(() => itemRefs.current[last]?.focus(), 0);
        break;
      }
      default:
        handled = false;
    }

    if (handled) {
      event.preventDefault();
      event.stopPropagation();
    }
  };

  const handleScroll = (event: React.UIEvent<HTMLDivElement>) => {
    const el = event.currentTarget;
    if (el.scrollTop + el.clientHeight >= el.scrollHeight - 80) {
      setRenderedCount((prev) => Math.min(prev + BATCH_SIZE, filteredItems.length));
    }
  };

  if (state.status === "loading" && !state.summary) {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.loading}</p>;
  }

  if (state.status === "failed") {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.failed}</p>;
  }

  if (items.length === 0 && !truncated) {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.empty}</p>;
  }

  return (
    <div
      ref={containerRef}
      data-testid="annotations-list-panel"
      className="flex flex-col gap-2 py-1 select-none"
      onCopy={(event) => {
        // Prevent copying annotations text to protect author's copy restriction
        event.preventDefault();
        event.stopPropagation();
      }}
      onScroll={handleScroll}
    >
      <div className="flex items-center justify-between gap-2 px-1">
        <label htmlFor={filterSelectId} className="shrink-0 text-xs text-muted-foreground">
          {t.filterLabel}
        </label>
        <select
          id={filterSelectId}
          aria-label={t.filterLabel}
          data-testid="annotation-filter-select"
          value={filter}
          onChange={(e) => {
            setFilter(e.target.value as AnnotationFilterKind);
            setRenderedCount(BATCH_SIZE);
            setFocusedIndex(0);
          }}
          className="h-7 w-auto rounded border border-input bg-background px-2 text-xs text-foreground focus-visible:outline-2 focus-visible:outline-ring"
        >
          <option value="all">{t.filter.all}</option>
          <option value="textMark">{t.filter.textMark}</option>
          <option value="note">{t.filter.note}</option>
          <option value="textBox">{t.filter.textBox}</option>
          <option value="callout">{t.filter.callout}</option>
          <option value="ink">{t.filter.ink}</option>
          <option value="stamp">{t.filter.stamp}</option>
          <option value="symbol">{t.filter.symbol}</option>
          <option value="shape">{t.filter.shape}</option>
        </select>
      </div>

      {truncated && (
        <div
          role="note"
          data-testid="annotation-truncated-banner"
          className="rounded bg-muted px-2 py-1.5 text-xs text-muted-foreground"
        >
          {t.truncated}
        </div>
      )}

      {filteredItems.length === 0 ? (
        <p className="px-2 py-4 text-sm text-muted-foreground">{t.empty}</p>
      ) : (
        <ul aria-label={t.title} className="flex flex-col gap-1.5">
          {visibleItems.map((item, index) => {
            const key = `${item.pageIndex}-${item.id}`;
            const kindName = kinds[item.kind];
            const pageText = t.page(item.pageIndex + 1);
            const hasText = item.text.trim().length > 0;
            const ariaLabel = t.itemLabel(kindName, item.pageIndex + 1, hasText ? item.text : undefined);
            const isFocused = focusedIndex === index;
            const replies = item.replies ?? [];
            const replyCount = replies.length;
            const isExpanded = expandedKeys.has(key);
            const showReplyToggle = replyCount > 0 || (allowed && onEdit !== undefined);
            const dateText = item.date ? formatPdfDate(item.date) : null;

            return (
              <li
                key={key}
                className={`flex flex-col rounded-lg border transition-colors ${
                  isFocused
                    ? "border-primary/50 bg-accent/60 text-accent-foreground"
                    : "border-border bg-card text-card-foreground"
                }`}
              >
                <button
                  ref={(el) => {
                    itemRefs.current[index] = el;
                  }}
                  type="button"
                  aria-label={ariaLabel}
                  aria-current={isFocused ? "true" : undefined}
                  data-testid="annotation-list-item"
                  data-annotation-kind={item.kind}
                  data-page-index={item.pageIndex}
                  onClick={() => {
                    setFocusedIndex(index);
                    handleActivate(item);
                  }}
                  onFocus={() => setFocusedIndex(index)}
                  onKeyDown={(event) => handleItemKeyDown(event, index)}
                  className="flex w-full cursor-pointer flex-col gap-1 rounded-lg p-2 text-left outline-offset-1 hover:bg-muted/50 focus-visible:outline-2 focus-visible:outline-primary"
                >
                  <div className="flex w-full items-center justify-between text-xs">
                    <span className="font-medium text-foreground">{kindName}</span>
                    <span className="text-muted-foreground">{pageText}</span>
                  </div>
                  {(item.author || dateText) && (
                    <div className="flex w-full flex-wrap items-center justify-between gap-x-2 text-[11px] text-muted-foreground">
                      {item.author && <span className="truncate font-medium text-foreground">{item.author}</span>}
                      {dateText && <span>{dateText}</span>}
                    </div>
                  )}
                  {hasText && (
                    <p
                      className="w-full truncate text-xs text-muted-foreground"
                      title={item.text}
                    >
                      {item.text}
                    </p>
                  )}
                </button>

                {showReplyToggle && (
                  <div className="px-2 pb-2">
                    <button
                      type="button"
                      aria-expanded={isExpanded}
                      aria-label={
                        replyCount > 0
                          ? isExpanded
                            ? rt.collapse(replyCount)
                            : rt.expand(replyCount)
                          : rt.addFirst
                      }
                      data-testid="annotation-replies-toggle"
                      onClick={() => toggleExpanded(key)}
                      className="flex items-center gap-1 rounded px-1 py-0.5 text-xs text-muted-foreground hover:bg-muted hover:text-foreground focus-visible:outline-2 focus-visible:outline-primary"
                    >
                      {replyCount > 0 ? (
                        isExpanded ? (
                          <ChevronDown className="size-3.5" aria-hidden="true" />
                        ) : (
                          <ChevronRight className="size-3.5" aria-hidden="true" />
                        )
                      ) : (
                        <MessageSquare className="size-3" aria-hidden="true" />
                      )}
                      <span>{replyCount > 0 ? rt.count(replyCount) : rt.addFirst}</span>
                    </button>

                    {isExpanded && (
                      <div className="mt-1.5">
                        <ReplyThread
                          compact
                          replies={replies}
                          allowed={allowed && onEdit !== undefined}
                          onAddReply={
                            onEdit
                              ? (text) =>
                                  onEdit({
                                    kind: "addReply",
                                    page: item.pageIndex,
                                    inReplyTo: item.id,
                                    text,
                                  })
                              : undefined
                          }
                          onEditReply={
                            onEdit
                              ? (replyId, text) =>
                                  onEdit({
                                    kind: "setNoteText",
                                    page: item.pageIndex,
                                    annotation: replyId,
                                    text,
                                  })
                              : undefined
                          }
                          onDeleteReply={
                            onEdit
                              ? (replyId) =>
                                  onEdit({
                                    kind: "deleteAnnotation",
                                    page: item.pageIndex,
                                    annotation: replyId,
                                  })
                              : undefined
                          }
                        />
                      </div>
                    )}
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
