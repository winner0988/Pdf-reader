// The suggested form fields of a page (B9-09, #929): outlines on the page and the list beside it,
// each with the same choice, and the two ways out.

import { useEffect, useId, useRef } from "react";

import { Button } from "@/components/ui/button";
import type { DetectedFieldsReview } from "@/features/forms/fieldDetection";
import type { PageSize, Rotation } from "@/features/shell/model";
import { rectToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import type { DetectedField } from "@/ipc/generated/contract";

const t = strings.forms.editMode;
const d = t.detect;

const describe = (field: DetectedField) => d.fieldLabel(field.name, t.kinds[field.kind]);

type DetectedFieldsOverlayProps = {
  review: DetectedFieldsReview;
  /** They are being added: what is ticked stays as it is. */
  busy: boolean;
  onTick: (places: readonly number[], ticked: boolean) => void;
  page: PageSize;
  rotation: Rotation;
  box: PageBox;
  left: number;
};

export function DetectedFieldsOverlay({ review, busy, onTick, page, rotation, box, left }: DetectedFieldsOverlayProps) {
  return (
    // Covers the page: its fields are not moved while the suggestions are looked at.
    <div
      data-detected-fields={review.page + 1}
      className="absolute"
      style={{ top: box.top, left, width: box.width, height: box.height }}
    >
      {review.fields.map((field, at) => {
        const area = rectToBox(field.rect, page, rotation, box);
        const ticked = !review.unticked.has(at);
        return (
          <button
            key={field.name}
            type="button"
            // The list has the same choice for the keyboard.
            tabIndex={-1}
            data-detected-field={field.name}
            disabled={busy}
            aria-label={describe(field)}
            aria-pressed={ticked}
            className={`absolute box-border rounded-[2px] border-2 ${
              ticked
                ? "border-primary bg-primary/20 hover:bg-primary/30"
                : "border-dashed border-muted-foreground/70 bg-transparent hover:bg-muted-foreground/10"
            }`}
            style={{ left: area.left, top: area.top, width: area.width, height: area.height }}
            onClick={() => onTick([at], !ticked)}
          />
        );
      })}
    </div>
  );
}

type DetectedFieldsPanelProps = {
  review: DetectedFieldsReview;
  busy: boolean;
  onTick: (places: readonly number[], ticked: boolean) => void;
  onAccept: () => void;
  onCancel: () => void;
};

export function DetectedFieldsPanel({ review, busy, onTick, onAccept, onCancel }: DetectedFieldsPanelProps) {
  const id = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  // The button that opened this is disabled now; the keyboard goes on here.
  useEffect(() => heading.current?.focus(), []);

  const all = review.fields.map((_, at) => at);
  const count = review.fields.length - review.unticked.size;
  return (
    <aside
      aria-labelledby={`${id}-title`}
      data-form-edit-panel=""
      className="flex w-80 shrink-0 flex-col border-l bg-background text-xs text-foreground"
    >
      <div className="space-y-1 border-b p-3">
        <h2 id={`${id}-title`} ref={heading} tabIndex={-1} className="text-sm font-medium outline-none">
          {d.title(review.page + 1, review.fields.length)}
        </h2>
        <p className="text-muted-foreground">{d.description}</p>
        <div className="flex gap-1 pt-1">
          <Button
            type="button"
            size="xs"
            variant="outline"
            disabled={busy || review.unticked.size === 0}
            onClick={() => onTick(all, true)}
          >
            {d.tickAll}
          </Button>
          <Button type="button" size="xs" variant="outline" disabled={busy || count === 0} onClick={() => onTick(all, false)}>
            {d.tickNone}
          </Button>
        </div>
      </div>
      <ul aria-labelledby={`${id}-title`} className="min-h-0 flex-1 overflow-y-auto p-2">
        {review.fields.map((field, at) => (
          <li key={field.name}>
            <label className="flex items-center gap-2 rounded px-1 py-1 hover:bg-muted">
              <input
                type="checkbox"
                className="size-3.5 shrink-0 accent-primary"
                checked={!review.unticked.has(at)}
                disabled={busy}
                onChange={(event) => onTick([at], event.target.checked)}
              />
              <span className="min-w-0 break-words">{describe(field)}</span>
            </label>
          </li>
        ))}
      </ul>
      <div className="flex justify-end gap-2 border-t p-3">
        <Button type="button" size="sm" variant="outline" disabled={busy} onClick={onCancel}>
          {d.cancel}
        </Button>
        <Button type="button" size="sm" disabled={busy || count === 0} onClick={onAccept}>
          {d.accept(count)}
        </Button>
      </div>
    </aside>
  );
}
