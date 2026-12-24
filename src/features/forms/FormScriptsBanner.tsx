// Why a form's scripts are off although the document has some (#908, ADR 0021).

import { TriangleAlert, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import type { FormScriptNotice } from "@/features/forms/formScripts";
import { strings } from "@/i18n";

const t = strings.forms.scripts;

type FormScriptsBannerProps = {
  notice: FormScriptNotice;
  onDismiss: () => void;
};

export function FormScriptsBanner({ notice, onDismiss }: FormScriptsBannerProps) {
  return (
    <div
      role="region"
      aria-label={t.bannerLabel}
      data-region="banner"
      data-form-scripts={notice}
      className="flex shrink-0 items-center gap-2 border-b border-amber-300 bg-amber-50 px-3 py-1.5 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100"
    >
      <TriangleAlert className="size-4 shrink-0" aria-hidden />
      {/* It can appear while the user is typing: a screen reader has to say it. */}
      <p role="alert" className="min-w-0 flex-1">
        {t.notices[notice]}
      </p>
      <Button type="button" variant="ghost" size="icon-sm" aria-label={t.dismiss} onClick={onDismiss}>
        <X />
      </Button>
    </div>
  );
}
