// What a page's label says once the user numbers a range of pages (#1007), as
// `ipc_contract::text::page_label` writes it: for the preview, and to say what is wrong before
// the main process refuses it.

import { LIMITS, type PageLabelStyle } from "@/ipc/generated/contract";

const ROMAN: readonly (readonly [number, string])[] = [
  [1000, "m"],
  [900, "cm"],
  [500, "d"],
  [400, "cd"],
  [100, "c"],
  [90, "xc"],
  [50, "l"],
  [40, "xl"],
  [10, "x"],
  [9, "ix"],
  [5, "v"],
  [4, "iv"],
  [1, "i"],
];

function roman(number: number): string {
  // There is no usual way to write 4000 and more.
  if (number > 3999) return String(number);
  let rest = number;
  let text = "";
  for (const [value, letters] of ROMAN) {
    while (rest >= value) {
      text += letters;
      rest -= value;
    }
  }
  return text;
}

/** a to z, then aa to zz, then aaa. */
function letters(number: number): string {
  return String.fromCharCode(97 + ((number - 1) % 26)).repeat(Math.floor((number - 1) / 26) + 1);
}

/** The label of the page numbered `number` (from 1). */
export function pageLabel(style: PageLabelStyle, prefix: string, number: number): string {
  switch (style) {
    case "decimal":
      return prefix + String(number);
    case "lowerRoman":
      return prefix + roman(number);
    case "upperRoman":
      return prefix + roman(number).toUpperCase();
    case "lowerAlpha":
      return prefix + letters(number);
    case "upperAlpha":
      return prefix + letters(number).toUpperCase();
    case "none":
      return prefix;
  }
}

/** `text` without the control and invisible characters a label cannot have
 * (`is_forbidden_label_char`), which may come along when it is pasted. */
export function cleanPrefix(text: string): string {
  // eslint-disable-next-line no-control-regex -- these are what is taken out
  return text.replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u202a-\u202e\u2060-\u2069\ufeff]/g, "");
}

/** The prefix of the labels in `style`, as typed in `text`. A label has no spaces at its ends: the
 * page box, which drops them from what is typed in it, would not find such a page. */
export function labelPrefix(style: PageLabelStyle, text: string): string {
  return style === "none" ? text.trim() : text.trimStart();
}

/** One range of pages and its labels, as typed: `first` and `last` from 1, NaN when no number. */
export type LabelForm = {
  first: number;
  last: number;
  style: PageLabelStyle;
  prefix: string;
  start: number;
};

/** The last number that letters are used for: they are repeated, `aa` after `z`. */
export const LAST_LETTERS = 26 * LIMITS.maxPageLabelBytes;

export type LabelProblem = "range" | "start" | "noPrefix" | "tooLong" | "pastLetters";

/** What is wrong with the form, or null. */
export function labelProblem(form: LabelForm, pageCount: number): LabelProblem | null {
  const { first, last, style, prefix, start } = form;
  if (!Number.isInteger(first) || !Number.isInteger(last) || first < 1 || last > pageCount || first > last) {
    return "range";
  }
  if (style === "none" && prefix.trim() === "") return "noPrefix";
  if (!Number.isInteger(start) || start < 1 || start > LIMITS.maxPageLabelStart) return "start";
  const bytes = new TextEncoder();
  const ofLetters = style === "lowerAlpha" || style === "upperAlpha";
  // Every label: a Roman number can be longer than the ones after it.
  for (let number = start; number <= start + last - first; number += 1) {
    // No prefix is short enough for these; and a large number would first make a very long text.
    if (ofLetters && number > LAST_LETTERS) return "pastLetters";
    if (bytes.encode(pageLabel(style, prefix, number)).length > LIMITS.maxPageLabelBytes) return "tooLong";
    if (style === "none") break;
  }
  return null;
}
