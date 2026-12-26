// Offers to turn a form's scripts on, or says why they are off (#908, ADR 0045). It appears while
// the user fills in the form, so it never takes the focus, and no button is the default one.

import { Calculator, TriangleAlert, X } from "lucide-react";
import { useLayoutEffect, useRef } from "react";

import { Button } from "@/components/ui/button";
import type { FormScriptsView } from "@/features/forms/formScripts";
import { strings } from "@/i18n";
import { cn } from "@/lib/utils";

const t = strings.forms.scripts;

type FormScriptsBarProps = {
  view: FormScriptsView;
  /** The bar has become `by` pixels higher (or lower, if negative). */
  onResize?: (by: number) => void;
  onTurnOn: () => void;
  onKeepOff: () => void;
  onDismiss: () => void;
};

export function FormScriptsBar({ view, onResize, onTurnOn, onKeepOff, onDismiss }: FormScriptsBarProps) {
  const { kind, status, offered, notice } = view;
  const text = notice !== null ? t.notices[notice] : offered && kind !== null ? t.offer[kind] : null;
  const bar = useRef<HTMLDivElement>(null);
  const height = useRef(0);
  const resized = useRef(onResize);
  useLayoutEffect(() => {
    resized.current = onResize;
  });
  useLayoutEffect(() => {
    const by = (bar.current?.offsetHeight ?? 0) - height.current;
    height.current += by;
    if (by !== 0) resized.current?.(by);
  }, [text]);
  // A document without form scripts will never have anything to say here.
  if (kind === null && status !== "stopped" && notice === null) return null;
  const Icon = notice !== null ? TriangleAlert : Calculator;
  return (
    <div
      ref={bar}
      {...(text !== null && {
        role: "region",
        "aria-label": t.barLabel,
        "data-region": "form-scripts",
        "data-form-scripts": notice ?? "offer",
      })}
      className={cn(
        text !== null &&
          "flex shrink-0 items-center gap-2 border-b border-amber-300 bg-amber-50 px-3 py-1.5 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100",
      )}
    >
      {text !== null && <Icon className="size-4 shrink-0" aria-hidden />}
      {/* There before its text is: screen readers announce what is put in a live region. */}
      <p role="status" className="min-w-0 flex-1">
        {text}
      </p>
      {text !== null &&
        (notice === null ? (
          <>
            <Button type="button" variant="outline" size="sm" onClick={onTurnOn}>
              {t.turnOn}
            </Button>
            <Button type="button" variant="outline" size="sm" onClick={onKeepOff}>
              {t.keepOff}
            </Button>
          </>
        ) : (
          <Button type="button" variant="ghost" size="icon-sm" aria-label={t.dismiss} onClick={onDismiss}>
            <X />
          </Button>
        ))}
    </div>
  );
}
