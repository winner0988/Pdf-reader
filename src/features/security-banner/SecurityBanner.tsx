import { ShieldAlert, X } from "lucide-react";
import type { Ref } from "react";

import { Button } from "@/components/ui/button";
import {
  bannerSummary,
  formScriptsSummary,
  scriptsRunning,
  type BannerFormScripts,
} from "@/features/security-banner/summary";
import { strings } from "@/i18n";
import type { SecurityFinding } from "@/ipc/generated/contract";

const t = strings.banner;

type SecurityBannerProps = {
  findings: SecurityFinding[];
  scanComplete: boolean;
  /** The form's scripts (#908): whether they run, and what they tried to do. */
  formScripts?: BannerFormScripts;
  detailsOpen: boolean;
  /** The details panel's id: every tab has its own (MVP-14). */
  detailsId: string;
  onToggleDetails: () => void;
  onDismiss: () => void;
  /** The details button, so focus can return to it when the panel closes. */
  detailsButtonRef?: Ref<HTMLButtonElement>;
};

/**
 * Shown when a document contains blocked content (or could not be scanned completely). There is
 * deliberately no way to allow or run anything here (ADR 0001, 0002); a form's scripts
 * have a bar and an entry in the status bar of their own (ADR 0045).
 */
export function SecurityBanner({
  findings,
  scanComplete,
  formScripts,
  detailsOpen,
  detailsId,
  onToggleDetails,
  onDismiss,
  detailsButtonRef,
}: SecurityBannerProps) {
  const summary = bannerSummary(findings, scanComplete, scriptsRunning(formScripts));
  const scripts = formScriptsSummary(formScripts);
  return (
    <div
      role="region"
      aria-label={t.label}
      data-region="banner"
      className="flex shrink-0 items-center gap-2 border-b border-amber-300 bg-amber-50 px-3 py-1.5 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100"
    >
      <ShieldAlert className="size-4 shrink-0" aria-hidden />
      <div className="min-w-0 flex-1">
        {summary !== "" && <p>{summary}</p>}
        {/* Says what a script tried while the user fills in the form, so it is announced. */}
        {formScripts && (formScripts.kind !== null || scripts.length > 0) && (
          <div role="status">
            {scripts.map((sentence) => (
              <p key={sentence}>{sentence}</p>
            ))}
          </div>
        )}
      </div>
      <Button
        ref={detailsButtonRef}
        variant="outline"
        size="sm"
        aria-expanded={detailsOpen}
        aria-controls={detailsId}
        onClick={onToggleDetails}
      >
        {t.details}
      </Button>
      <Button variant="ghost" size="icon-sm" aria-label={t.dismiss} onClick={onDismiss}>
        <X />
      </Button>
    </div>
  );
}
