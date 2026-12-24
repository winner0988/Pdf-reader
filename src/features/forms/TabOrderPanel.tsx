// "Tab Order" panel for Form Edit Mode (B7-05, #687, ADR 0030):
// Lists editable fields on the current page in `/Annots` order with 1-based indices, lets the user
// move any field up or down (mouse or keyboard), and offers "Sort by Position" (top-to-bottom,
// left-to-right).

import { ArrowDown, ArrowUp, ArrowUpDown } from "lucide-react";
import type { KeyboardEvent } from "react";

import { Button } from "@/components/ui/button";
import { sortFieldsByPosition } from "@/features/forms/formEditModel";
import { strings } from "@/i18n";
import type { EditableFormField, FieldId } from "@/ipc/generated/contract";

const t = strings.forms.editMode;
const tp = t.tabOrderPanel;

type TabOrderPanelProps = {
  /** 1-based current page number. */
  pageNumber: number;
  fields: readonly EditableFormField[];
  selectedId: FieldId | null;
  busy: boolean;
  error: string | null;
  onSelect: (id: FieldId) => void;
  onReorder: (orderedIds: FieldId[]) => void;
  onAlreadySorted?: () => void;
};

export function TabOrderPanel({
  pageNumber,
  fields,
  selectedId,
  busy,
  error,
  onSelect,
  onReorder,
  onAlreadySorted,
}: TabOrderPanelProps) {
  const move = (fromIndex: number, delta: -1 | 1) => {
    const toIndex = fromIndex + delta;
    if (toIndex < 0 || toIndex >= fields.length) return;
    const ids = fields.map((f) => f.id);
    const [movedId] = ids.splice(fromIndex, 1);
    ids.splice(toIndex, 0, movedId!);
    onReorder(ids);
  };

  const sortByPosition = () => {
    if (fields.length < 2) return;
    const sorted = sortFieldsByPosition(fields);
    const same = sorted.every((id, i) => id === fields[i]?.id);
    if (same) {
      onAlreadySorted?.();
      return;
    }
    onReorder(sorted);
  };

  const onItemKeyDown = (index: number) => (event: KeyboardEvent<HTMLElement>) => {
    if (busy) return;
    if (event.altKey && event.key === "ArrowUp" && index > 0) {
      event.preventDefault();
      move(index, -1);
    } else if (event.altKey && event.key === "ArrowDown" && index < fields.length - 1) {
      event.preventDefault();
      move(index, 1);
    }
  };

  return (
    <div className="flex flex-col gap-3" data-tab-order-panel="">
      <div>
        <h3 className="text-xs font-semibold text-foreground">{tp.title(pageNumber)}</h3>
        <p className="mt-1 text-xs text-muted-foreground">{tp.description}</p>
      </div>

      <Button
        type="button"
        variant="outline"
        size="sm"
        disabled={busy || fields.length < 2}
        onClick={sortByPosition}
        className="w-full justify-center gap-1.5"
      >
        <ArrowUpDown className="size-3.5" aria-hidden />
        {tp.sortByPosition}
      </Button>

      {error && (
        <p role="alert" className="rounded border border-destructive/40 bg-destructive/10 px-2 py-1.5 text-xs text-destructive">
          {error}
        </p>
      )}

      {fields.length === 0 ? (
        <p className="text-xs text-muted-foreground">{tp.empty}</p>
      ) : (
        <ol aria-label={tp.listLabel} className="flex flex-col gap-1">
          {fields.map((field, idx) => {
            const name = field.name || t.unnamedField;
            const kindLabel = t.kinds[field.kind];
            const isSelected = field.id === selectedId;
            return (
              <li
                key={field.id}
                data-tab-order-item={field.id}
                onKeyDown={onItemKeyDown(idx)}
                className={`flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs ${
                  isSelected ? "border-primary bg-primary/10" : "border-border bg-background"
                }`}
              >
                <span className="w-5 shrink-0 font-mono text-[11px] text-muted-foreground">{idx + 1}</span>
                <button
                  type="button"
                  aria-pressed={isSelected}
                  onClick={() => onSelect(field.id)}
                  className="min-w-0 flex-1 truncate text-left font-medium hover:underline focus-visible:outline-2 focus-visible:outline-primary"
                >
                  {name}
                  <span className="ml-1 font-normal text-muted-foreground">({kindLabel})</span>
                </button>
                <div className="flex shrink-0 items-center gap-0.5">
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-xs"
                    aria-label={tp.moveUp(name)}
                    disabled={busy || idx === 0}
                    onClick={() => move(idx, -1)}
                  >
                    <ArrowUp className="size-3.5" aria-hidden />
                  </Button>
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-xs"
                    aria-label={tp.moveDown(name)}
                    disabled={busy || idx === fields.length - 1}
                    onClick={() => move(idx, 1)}
                  >
                    <ArrowDown className="size-3.5" aria-hidden />
                  </Button>
                </div>
              </li>
            );
          })}
        </ol>
      )}
    </div>
  );
}
