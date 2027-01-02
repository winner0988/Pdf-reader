// What the user is told when saving fails (B2-02): why, that the changes are still there, and
// what to try.

import type { ErrorCode, IpcError } from "@/ipc/generated/contract";
import { strings } from "@/i18n";

/** Failures where saving a copy elsewhere may still work. */
const SAVE_AS_HELPS: ErrorCode[] = ["readOnly", "fileInUse", "changedOnDisk", "unwritable", "diskFull"];

export function saveErrorCode(failure: unknown): ErrorCode {
  const code = (failure as Partial<IpcError> | null)?.code;
  return typeof code === "string" && code in strings.error.messages ? code : "internal";
}

/** The reason, then that nothing was lost, then (when it can help) to save a copy instead. A
 * damaged file (#958) says itself what became of the changes. */
export function saveFailure(failure: unknown): string {
  const code = saveErrorCode(failure);
  if (code === "damaged") return strings.error.messages.damaged;
  const advice = SAVE_AS_HELPS.includes(code) ? ` ${strings.saving.trySaveAs}` : "";
  const reason = code === "encrypted" ? strings.saving.passwordAgain : strings.error.messages[code];
  return `${reason} ${strings.saving.keptChanges}${advice}`;
}

/** Whether "save as" is worth offering after `failure`. */
export function saveAsHelps(failure: unknown): boolean {
  return SAVE_AS_HELPS.includes(saveErrorCode(failure));
}

/** What to say when an edit was not made: the reasons the user can do something about or has to
 * know, or else `otherwise`. */
export function editFailure(error: unknown, otherwise: string): string {
  switch (saveErrorCode(error)) {
    // Too many unsaved changes to keep (B2-05, B2-13): saving makes room.
    case "limitExceeded":
      return strings.pages.saveFirst;
    // Repairing the file would take pages or fields away (#958).
    case "damaged":
      return strings.error.messages.damaged;
    // Undoing could change another annotation (#1031).
    case "cannotUndo":
      return strings.error.messages.cannotUndo;
    default:
      return otherwise;
  }
}
