import { Check, LockKeyhole, MonitorOff, ScanText, ShieldCheck, TriangleAlert } from "lucide-react";

import type { FormScriptsStatus } from "@/features/forms/formScripts";
import { formatZoom } from "@/features/shell/format";
import type { Zoom } from "@/features/shell/model";
import { strings } from "@/i18n";
import type { CaptureProtection } from "@/ipc/generated/contract";

const t = strings.forms.scripts;

type StatusBarProps = {
  document: { displayName: string; currentPage: number; pageCount: number; zoom: Zoom } | null;
  /** Link target under the pointer (MVP-12). */
  hoverTarget?: string;
  /** A passing message, such as why Ctrl+C did nothing; screen readers announce it. */
  hint?: string;
  /** The hint reports a completed save (not a warning): it gets the checkmark. */
  hintDone?: boolean;
  /** What the document's author restricts (MVP-19). */
  restriction?: string | null;
  /** Scanned pages are being read (B2-10): how far it is, and a way to stop it. */
  ocr?: { text: string; onStop: () => void };
  /** The page shown has text that was recognised from its picture, and may be wrong (B2-10). */
  ocrNote?: string | null;
  /** The document is marked as sensitive (B3-05): its copied text stays out of the clipboard history. */
  sensitive?: boolean;
  /**
   * Whether the window is kept out of screen captures (B3-13, ADR 0023): while any tab has a
   * sensitive document, so this tab's too, sensitive or not.
   */
  capture?: CaptureProtection;
  /**
   * The form has scripts, which the user can turn on and off (#908, ADR 0045). Here rather than in
   * the banner of blocked content, which can be closed: this entry stays.
   */
  formScripts?: { status: FormScriptsStatus; onToggle: () => void } | null;
};

export function StatusBar({
  document,
  hoverTarget,
  hint,
  hintDone = false,
  restriction,
  ocr,
  ocrNote,
  sensitive,
  capture = "off",
  formScripts,
}: StatusBarProps) {
  return (
    <footer className="flex h-7 shrink-0 items-center gap-4 border-t bg-muted/60 px-3 text-xs text-muted-foreground">
      {document && (
        <>
          <span className="truncate">{document.displayName}</span>
          {sensitive && (
            <span className="flex shrink-0 items-center gap-1" title={strings.sensitive.badgeNote}>
              <ShieldCheck aria-hidden className="size-3" />
              {strings.sensitive.badge}
            </span>
          )}
          {capture === "on" && (
            <span className="flex shrink-0 items-center gap-1" title={strings.sensitive.captureOnNote}>
              <MonitorOff aria-hidden className="size-3" />
              {strings.sensitive.captureOn}
            </span>
          )}
          {capture === "failed" && (
            <span className="flex shrink-0 items-center gap-1 text-destructive" title={strings.sensitive.captureFailedNote}>
              <TriangleAlert aria-hidden className="size-3" />
              {strings.sensitive.captureFailed}
            </span>
          )}
          {restriction && (
            <span className="flex shrink-0 items-center gap-1">
              <LockKeyhole aria-hidden className="size-3" />
              {restriction}
            </span>
          )}
          {ocr && (
            <span className="flex shrink-0 items-center gap-2">
              <span role="status">{ocr.text}</span>
              <button
                type="button"
                aria-label={strings.ocr.stopLabel}
                className="underline underline-offset-2 hover:text-foreground"
                onClick={ocr.onStop}
              >
                {strings.ocr.stop}
              </button>
            </span>
          )}
          {ocrNote && (
            <span data-testid="ocr-note" className="flex shrink-0 items-center gap-1">
              <ScanText aria-hidden className="size-3" />
              {ocrNote}
            </span>
          )}
          {formScripts && (
            <span data-testid="form-scripts-entry" className="flex shrink-0 items-center gap-2">
              {/* The user hears that they are on, or off: turning them on takes a moment. */}
              <span role="status">{t.entry[formScripts.status]}</span>
              {formScripts.status !== "stopped" && (
                // Not `disabled` while they are being turned on: that would drop the focus.
                <button
                  type="button"
                  aria-label={formScripts.status === "on" ? t.entryTurnOff : t.entryTurnOn}
                  aria-disabled={formScripts.status === "enabling" || undefined}
                  className="underline underline-offset-2 hover:text-foreground aria-disabled:no-underline aria-disabled:opacity-50"
                  onClick={formScripts.onToggle}
                >
                  {formScripts.status === "on" ? t.turnOff : t.turnOn}
                </button>
              )}
            </span>
          )}
          {hoverTarget ? (
            <span className="ml-auto truncate">{hoverTarget}</span>
          ) : (
            <span role="status" className="ml-auto inline-flex items-center truncate">
              {hintDone && hint !== undefined && (
                <Check
                  aria-hidden="true"
                  className="mr-1 size-3.5 shrink-0 text-primary animate-in fade-in-0 zoom-in-75 duration-200 ease-out motion-reduce:animate-none"
                />
              )}
              <span className="truncate">{hint}</span>
            </span>
          )}
          <span className="shrink-0">
            {strings.statusBar.pageStatus(document.currentPage, document.pageCount, formatZoom(document.zoom))}
          </span>
        </>
      )}
    </footer>
  );
}
