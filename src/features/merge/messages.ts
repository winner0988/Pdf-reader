// Localized failure and skip messages for multi-PDF merge (B5-03, #440, ADR 0032).

import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type { ErrorCode } from "@/ipc/generated/contract";

export function mergeFailure(failure: unknown): string {
  const code = errorCodeOf(failure);
  if (code === "cancelled") return strings.mergeMany.cancelled;
  return (
    strings.mergeMany.failures[code] ??
    (strings.error.messages[code] || strings.mergeMany.failed)
  );
}

export function mergeSkipReason(code: ErrorCode): string {
  return (
    strings.mergeMany.skipReasons[code] ??
    (strings.error.messages[code] || strings.mergeMany.failed)
  );
}
