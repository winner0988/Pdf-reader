// Banner shown when a document opens with one or more default-hidden layers (B5-05, Issue #442).

import { Layers, X } from "lucide-react";

import { Button } from "@/components/ui/button";
import { strings } from "@/i18n";

const t = strings.layers;

export type LayersBannerProps = {
  hiddenCount: number;
  truncated?: boolean;
  onOpenLayers: () => void;
  onDismiss: () => void;
};

export function LayersBanner({
  hiddenCount,
  truncated = false,
  onOpenLayers,
  onDismiss,
}: LayersBannerProps) {
  return (
    <div
      role="region"
      aria-label={t.bannerLabel}
      data-region="banner"
      data-testid="layers-banner"
      className="flex shrink-0 items-center gap-2 border-b border-amber-300 bg-amber-50 px-3 py-1.5 text-sm text-amber-900 dark:border-amber-700 dark:bg-amber-950 dark:text-amber-100"
    >
      <Layers className="size-4 shrink-0" aria-hidden />
      <p className="min-w-0 flex-1">{t.bannerText(hiddenCount, truncated)}</p>
      <Button type="button" variant="outline" size="sm" onClick={onOpenLayers}>
        {t.openTab}
      </Button>
      <Button type="button" variant="ghost" size="icon-sm" aria-label={t.dismiss} onClick={onDismiss}>
        <X />
      </Button>
    </div>
  );
}
