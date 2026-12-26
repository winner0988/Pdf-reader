// What the user is told when no PDF could be made (B3-03, B10-02).

import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import type { ErrorCode } from "@/ipc/generated/contract";

type Failures = Partial<Record<ErrorCode, string>>;

function textOf(failure: unknown, failures: Failures): string {
  const code = errorCodeOf(failure);
  return failures[code] ?? (strings.error.messages[code] || strings.create.failed);
}

/** The text for the failure's code in the dialog for files, else the general one for that code. */
export function createFailure(failure: unknown): string {
  return textOf(failure, strings.create.failures);
}

/** The same for blank pages: there is no file the user could have chosen wrongly. */
export function blankFailure(failure: unknown): string {
  return textOf(failure, strings.createBlank.failures);
}

/** The same for what was copied. */
export function clipboardFailure(failure: unknown): string {
  return textOf(failure, strings.createClipboard.failures);
}
