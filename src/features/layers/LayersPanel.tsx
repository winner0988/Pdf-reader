// Sidebar "Layers" tab (B5-05, Issue #442): lists entries from `/OCProperties /D /Order`,
// indented by depth, supporting labels, checkboxes, radio buttons, and locked entries.
// Toggling only changes MuPDF's in-memory view state and never modifies the file.

import { Check, Lock } from "lucide-react";
import { useRef, type KeyboardEvent } from "react";

import type { LayersState } from "@/features/layers/useLayers";
import { strings } from "@/i18n";
import { LIMITS, type LayerEntry } from "@/ipc/generated/contract";
import { cn } from "@/lib/utils";

const t = strings.layers;

/** Cap visual indent depth so deeply nested `/Order` trees remain readable in the 280px sidebar. */
const MAX_VISUAL_INDENT_DEPTH = 10;
const INDENT_STEP_PX = 16;

export type LayersPanelProps = {
  layers?: LayersState;
};

function EntryControl({
  entry,
  toggling,
  onToggle,
  registerRef,
  onKeyDown,
}: {
  entry: LayerEntry;
  toggling: boolean;
  onToggle: (index: number) => void;
  registerRef: (index: number, el: HTMLButtonElement | null) => void;
  onKeyDown: (event: KeyboardEvent<HTMLButtonElement>, index: number) => void;
}) {
  const displayName = entry.name || t.unnamed;
  const role = entry.kind === "radiobox" ? "radio" : "checkbox";
  const disabled = entry.locked || toggling;

  return (
    <button
      ref={(el) => registerRef(entry.index, el)}
      type="button"
      role={role}
      aria-checked={entry.visible}
      disabled={disabled}
      data-layer-index={entry.index}
      data-layer-kind={entry.kind}
      data-layer-locked={entry.locked ? "true" : undefined}
      onClick={() => {
        if (!entry.locked && !toggling) onToggle(entry.index);
      }}
      onKeyDown={(event) => onKeyDown(event, entry.index)}
      className={cn(
        "flex w-full items-center gap-2 rounded-md px-1.5 py-1 text-left text-sm transition-colors",
        "focus-visible:outline-2 focus-visible:outline-primary",
        entry.locked
          ? "cursor-not-allowed text-muted-foreground opacity-75"
          : "hover:bg-accent hover:text-accent-foreground",
      )}
    >
      {entry.kind === "radiobox" ? (
        <span
          aria-hidden
          className={cn(
            "flex size-4 shrink-0 items-center justify-center rounded-full border",
            entry.visible ? "border-primary" : "border-muted-foreground/60",
          )}
        >
          {entry.visible && <span className="size-2 rounded-full bg-primary" />}
        </span>
      ) : (
        <span
          aria-hidden
          className={cn(
            "flex size-4 shrink-0 items-center justify-center rounded-sm border",
            entry.visible
              ? "border-primary bg-primary text-primary-foreground"
              : "border-muted-foreground/60 bg-background",
          )}
        >
          {entry.visible && <Check className="size-3" />}
        </span>
      )}
      <span className="min-w-0 flex-1 break-words">{displayName}</span>
      {entry.locked && (
        <span className="inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
          <Lock className="size-3" aria-hidden />
          <span>{t.locked}</span>
        </span>
      )}
    </button>
  );
}

export function LayersPanel({ layers }: LayersPanelProps) {
  const buttonRefs = useRef(new Map<number, HTMLButtonElement>());

  if (!layers || layers.view.status === "none") {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.empty}</p>;
  }
  if (layers.view.status === "loading") {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.loading}</p>;
  }
  if (layers.view.status === "failed") {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.failed}</p>;
  }

  const { entries, truncated, unlistedHiddenCount, scanTruncated } = layers.view.result;
  const hasAnyContent =
    entries.length > 0 || unlistedHiddenCount > 0 || truncated || scanTruncated;

  if (!hasAnyContent) {
    return <p className="px-2 py-4 text-sm text-muted-foreground">{t.empty}</p>;
  }

  const interactiveIndices = entries
    .filter((entry) => entry.kind !== "label" && !entry.locked)
    .map((entry) => entry.index);

  const registerRef = (index: number, el: HTMLButtonElement | null) => {
    if (el) buttonRefs.current.set(index, el);
    else buttonRefs.current.delete(index);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLButtonElement>, currentIndex: number) => {
    if (interactiveIndices.length === 0) return;
    const pos = interactiveIndices.indexOf(currentIndex);
    if (pos === -1) return;

    let nextPos: number | null = null;
    if (event.key === "ArrowDown") {
      nextPos = Math.min(pos + 1, interactiveIndices.length - 1);
    } else if (event.key === "ArrowUp") {
      nextPos = Math.max(pos - 1, 0);
    } else if (event.key === "Home") {
      nextPos = 0;
    } else if (event.key === "End") {
      nextPos = interactiveIndices.length - 1;
    }

    if (nextPos !== null && nextPos !== pos) {
      event.preventDefault();
      const targetIndex = interactiveIndices[nextPos]!;
      buttonRefs.current.get(targetIndex)?.focus();
    }
  };

  return (
    <div className="flex flex-col gap-2 py-2" data-testid="layers-panel">
      <p className="px-1 text-xs text-muted-foreground">{t.viewOnlyNote}</p>

      {layers.toggleFailed && (
        <p role="alert" className="rounded-md bg-destructive/10 px-2 py-1.5 text-xs text-destructive">
          {t.toggleFailed}
        </p>
      )}

      {truncated && (
        <p
          role="note"
          data-testid="layers-truncated"
          className="rounded-md bg-muted px-2 py-1.5 text-xs text-muted-foreground"
        >
          {t.truncatedNote(LIMITS.maxLayers)}
        </p>
      )}

      {unlistedHiddenCount > 0 && (
        <p
          role="note"
          data-testid="layers-unlisted-hidden"
          className="rounded-md border border-amber-300 bg-amber-50 px-2 py-1.5 text-xs text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100"
        >
          {t.unlistedHiddenNote(unlistedHiddenCount, scanTruncated)}
        </p>
      )}

      {scanTruncated && unlistedHiddenCount === 0 && (
        <p
          role="note"
          data-testid="layers-scan-truncated"
          className="rounded-md bg-muted px-2 py-1.5 text-xs text-muted-foreground"
        >
          {t.scanTruncatedNote}
        </p>
      )}

      {entries.length > 0 && (
        <ul aria-label={t.listLabel} className="flex flex-col gap-0.5">
          {entries.map((entry) => {
            const visualDepth = Math.min(entry.depth, MAX_VISUAL_INDENT_DEPTH);
            return (
              <li
                key={entry.index}
                data-depth={entry.depth}
                style={{ paddingLeft: `${visualDepth * INDENT_STEP_PX}px` }}
              >
                {entry.kind === "label" ? (
                  <div
                    data-layer-index={entry.index}
                    data-layer-kind="label"
                    className="px-1.5 py-1 text-xs font-semibold text-muted-foreground break-words"
                  >
                    {entry.name || t.unnamed}
                  </div>
                ) : (
                  <EntryControl
                    entry={entry}
                    toggling={layers.toggling}
                    onToggle={layers.toggle}
                    registerRef={registerRef}
                    onKeyDown={handleKeyDown}
                  />
                )}
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
