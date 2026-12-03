// "Edit text" (B7-13, #750, ADR 0036): what the page checks of the new words of a line before
// asking the main process, and what the editor tells the user before it puts them in.

import { isDisallowedWordChar } from "@/features/ocr/model";
import { errorCodeOf } from "@/features/viewer/renderer";
import { strings } from "@/i18n";
import { LIMITS, type EditableLine, type PreparedTextLine } from "@/ipc/generated/contract";

const utf8 = new TextEncoder();

/** How much longer than the line, in points, the new words may come out before the editor says so. */
export const LONGER_SLACK_PT = 0.5;

/**
 * The words as they go on the page: one line, the gaps between words one space each (a line
 * break or a tab pasted in among them too), nothing before or after them.
 */
export function lineText(text: string): string {
  return text.replace(/[ \t\r\n\f\v]+/g, " ").trim();
}

/**
 * Why the words cannot be sent, or null: what `validate::check_editable_line_text` checks, of the
 * words as they go on the page ([`lineText`]).
 */
export function validateLineText(text: string): string | null {
  const t = strings.editText;
  const words = lineText(text);
  if (words === "") return t.emptyError;
  if (utf8.encode(words).length > LIMITS.maxEditableLineBytes) return t.tooLongError;
  for (const char of words) {
    if (isDisallowedWordChar(char)) return t.controlCharError;
  }
  return null;
}

/** How long the line is along its baseline, in points: its width, whichever way it runs. */
export function lineLength(line: EditableLine): number {
  const { ul, ur } = line.quad;
  return Math.hypot(ur.x - ul.x, ur.y - ul.y);
}

/**
 * What the editor says about the prepared words before it puts them in, if anything: another
 * font stands in for the line's own (ADR 0036 asks that it always be said), the font may only be
 * viewed and printed, or the words come out longer than the line, or so long that they reach
 * the text beyond it or the edge of the page. The words go in at once when there is nothing to
 * say, else when the user presses Enter again.
 */
export function notesOn(line: EditableLine, prepared: PreparedTextLine): string[] {
  const t = strings.editText;
  const notes: string[] = [];
  if (prepared.substituted || line.scanned) notes.push(t.substituted(prepared.fontName));
  if (prepared.viewOnly) notes.push(t.viewOnly(prepared.fontName));
  // Words no longer than the line reach no further than it did, whatever lies beyond.
  const longer = prepared.width - lineLength(line);
  if (longer > LONGER_SLACK_PT) {
    const points = Math.ceil(longer);
    notes.push(prepared.width > line.room + LONGER_SLACK_PT ? t.overlaps(points) : t.longer(points));
  }
  return notes;
}

/** What to tell the user when getting the words ready or putting them in failed. */
export function lineProblem(error: unknown): string {
  const t = strings.editText;
  const code = errorCodeOf(error);
  switch (code) {
    case "invalidArgument":
      return t.changed;
    case "signed":
      return t.unusable.signed;
    case "notAllowed":
      return t.unusable.notAllowed;
    case "limitExceeded":
      return strings.pages.saveFirst;
    case "fontUnavailable":
    case "fontInvalid":
    case "fontNotTrueType":
    case "fontVariable":
    case "fontColour":
    case "fontNotEmbeddable":
    case "fontMissingGlyphs":
      return t.noFont;
    default:
      // An unexpected error says no more than that the line was not changed.
      return (code !== "internal" && strings.error.messages[code]) || t.failed;
  }
}
