// Pure geometry, draft state, validation, diffing, and Tab-order sorting for editing form fields
// (B7-05, #687, ADR 0030). Kept free of React/DOM so every invariant can be unit-tested directly.

import { dragged, keptOnPage, moved, rectOfBox, type Box } from "@/features/annotations/tools";
import type { PageSize, Rotation } from "@/features/shell/model";
import { displayedSize, rectToBox, type PageBox } from "@/features/viewer/layout";
import { strings } from "@/i18n";
import {
  LIMITS,
  type EditableFormField,
  type FieldBorderStyle,
  type FieldColor,
  type FieldColorValue,
  type FieldFont,
  type FieldId,
  type FieldMaxLen,
  type FieldOption,
  type FieldPropertiesPatch,
  type FieldTextColorValue,
  type NewFieldKind,
  type NewFieldProperties,
  type Point,
  type Rect,
  type Rgb,
  type TextAlign,
} from "@/ipc/generated/contract";

export const NEW_FIELD_KINDS: readonly NewFieldKind[] = [
  "text",
  "checkbox",
  "radio",
  "combo",
  "list",
  "signature",
];

export const BORDER_STYLES: readonly FieldBorderStyle[] = [
  "solid",
  "dashed",
  "beveled",
  "inset",
  "underline",
];

export const FIELD_FONTS: readonly FieldFont[] = ["helvetica", "times", "courier"];
export const TEXT_ALIGNS: readonly TextAlign[] = ["left", "center", "right"];

/** Sensible default size (PDF points) when placing a field by keyboard or single click. */
export const DEFAULT_FIELD_SIZE: Record<NewFieldKind, { width: number; height: number }> = {
  text: { width: 160, height: 24 },
  checkbox: { width: 18, height: 18 },
  radio: { width: 18, height: 18 },
  combo: { width: 160, height: 24 },
  list: { width: 160, height: 72 },
  signature: { width: 180, height: 48 },
};

const BLACK: Rgb = { r: 0, g: 0, b: 0 };
const WHITE: Rgb = { r: 255, g: 255, b: 255 };
const DEFAULT_BORDER_COLOR: Rgb = { r: 100, g: 116, b: 139 };

const encoder = new TextEncoder();
export const utf8Bytes = (text: string): number => encoder.encode(text).length;

/** Matches `ipc_contract::text::is_note_text` without newline: no control chars or invisible bidi/format chars. */
const FORBIDDEN_LINE_RE =
  // eslint-disable-next-line no-control-regex
  /[\u0000-\u001F\u007F-\u009F\u061C\u200B-\u200F\u202A-\u202E\u2060-\u2069\uFEFF]/;

export function defaultFieldRectAt(kind: NewFieldKind, center: Point, page: PageSize): Rect {
  const size = DEFAULT_FIELD_SIZE[kind];
  const width = Math.max(LIMITS.minFieldSidePt, Math.min(size.width, page.widthPt));
  const height = Math.max(LIMITS.minFieldSidePt, Math.min(size.height, page.heightPt));
  return keptOnPage(
    {
      x0: center.x - width / 2,
      y0: center.y - height / 2,
      x1: center.x + width / 2,
      y1: center.y + height / 2,
    },
    page,
  );
}

/** Places a new radio button next to (below, or beside if near bottom) an existing button in the group. */
export function nextRadioButtonRect(source: Rect, page: PageSize): Rect {
  const width = Math.max(source.x1 - source.x0, LIMITS.minFieldSidePt);
  const height = Math.max(source.y1 - source.y0, LIMITS.minFieldSidePt);
  const gap = 8;
  if (source.y1 + gap + height <= page.heightPt) {
    return keptOnPage(
      { x0: source.x0, y0: source.y1 + gap, x1: source.x0 + width, y1: source.y1 + gap + height },
      page,
    );
  }
  if (source.x1 + gap + width <= page.widthPt) {
    return keptOnPage(
      { x0: source.x1 + gap, y0: source.y0, x1: source.x1 + gap + width, y1: source.y0 + height },
      page,
    );
  }
  return keptOnPage(
    { x0: source.x0, y0: Math.max(0, source.y0 - gap - height), x1: source.x0 + width, y1: Math.max(height, source.y0 - gap) },
    page,
  );
}

/** Default properties sent when creating a brand-new field of `kind`. */
export function defaultNewFieldProperties(
  kind: NewFieldKind,
  extra?: Partial<NewFieldProperties>,
): NewFieldProperties {
  return {
    readOnly: false,
    required: false,
    print: true,
    hidden: false,
    borderColor: DEFAULT_BORDER_COLOR,
    backgroundColor: kind === "signature" ? undefined : WHITE,
    borderWidth: 1,
    borderStyle: kind === "signature" ? "dashed" : "solid",
    font: "helvetica",
    fontSize: 12,
    textColor: BLACK,
    multiline: false,
    comb: false,
    align: "left",
    doNotScroll: false,
    doNotSpellCheck: false,
    checked: false,
    options: [],
    editable: false,
    ...extra,
  };
}

export function rgbToHex(rgb: Rgb): string {
  const hex = (n: number) => Math.max(0, Math.min(255, Math.round(n))).toString(16).padStart(2, "0");
  return `#${hex(rgb.r)}${hex(rgb.g)}${hex(rgb.b)}`;
}

export function hexToRgb(hex: string): Rgb | null {
  const match = /^#?([0-9a-f]{6})$/i.exec(hex.trim());
  if (!match) return null;
  const raw = match[1]!;
  return {
    r: Number.parseInt(raw.slice(0, 2), 16),
    g: Number.parseInt(raw.slice(2, 4), 16),
    b: Number.parseInt(raw.slice(4, 6), 16),
  };
}

export function sameRgb(a: Rgb, b: Rgb): boolean {
  return a.r === b.r && a.g === b.g && a.b === b.b;
}

export type ColorDraft = {
  mode: "transparent" | "rgb" | "other";
  hex: string;
};

export type TextColorDraft = {
  mode: "rgb" | "other";
  hex: string;
};

export type FieldDraft = {
  name: string;
  tooltip: string;
  readOnly: boolean;
  required: boolean;
  print: boolean;
  hidden: boolean;
  borderColor: ColorDraft;
  backgroundColor: ColorDraft;
  /** String representation; empty string when originally `null` ("other") means untouched. */
  borderWidth: string;
  borderStyle: FieldBorderStyle | "other";
  font: FieldFont | "other";
  /** String representation; empty string when originally `null` ("other") means untouched. */
  fontSize: string;
  textColor: TextColorDraft;
  defaultValue: string;
  multiline: boolean;
  /** String representation; "" = unlimited unless originally "other" and untouched. */
  maxLen: string;
  maxLenTouched: boolean;
  comb: boolean;
  align: TextAlign | "other";
  doNotScroll: boolean;
  doNotSpellCheck: boolean;
  exportValue: string;
  exportValueTouched: boolean;
  checked: boolean;
  options: FieldOption[];
  editable: boolean;
};

function colorDraftFromValue(value: FieldColorValue, fallback: Rgb): ColorDraft {
  if (value === "transparent") return { mode: "transparent", hex: rgbToHex(fallback) };
  if (value === "other") return { mode: "other", hex: rgbToHex(fallback) };
  return { mode: "rgb", hex: rgbToHex(value.rgb) };
}

function textColorDraftFromValue(value: FieldTextColorValue): TextColorDraft {
  if (value === "other") return { mode: "other", hex: rgbToHex(BLACK) };
  return { mode: "rgb", hex: rgbToHex(value.rgb) };
}

export function draftFromField(field: EditableFormField): FieldDraft {
  const maxLen =
    field.maxLen === "unlimited" || field.maxLen === "other" ? "" : String(field.maxLen.limit);
  return {
    name: field.name,
    tooltip: field.tooltip,
    readOnly: field.readOnly,
    required: field.required,
    print: field.print,
    hidden: field.hidden,
    borderColor: colorDraftFromValue(field.borderColor, DEFAULT_BORDER_COLOR),
    backgroundColor: colorDraftFromValue(field.backgroundColor, WHITE),
    borderWidth: field.borderWidth === null ? "" : String(field.borderWidth),
    borderStyle: field.borderStyle ?? "other",
    font: field.font ?? "other",
    fontSize: field.fontSize === null ? "" : String(field.fontSize),
    textColor: textColorDraftFromValue(field.textColor),
    defaultValue: field.defaultValue,
    multiline: field.multiline,
    maxLen,
    maxLenTouched: false,
    comb: field.comb,
    align: field.align ?? "other",
    doNotScroll: field.doNotScroll,
    doNotSpellCheck: field.doNotSpellCheck,
    exportValue: field.exportValue ?? "",
    exportValueTouched: false,
    checked: field.checked,
    options: field.options.map((o) => ({ ...o })),
    editable: field.editable,
  };
}

function fullNameOf(ancestorPrefix: string, partial: string): string {
  return ancestorPrefix ? `${ancestorPrefix}.${partial}` : partial;
}

function optionsEqual(a: readonly FieldOption[], b: readonly FieldOption[]): boolean {
  if (a.length !== b.length) return false;
  return a.every((item, i) => item.value === b[i]!.value && item.label === b[i]!.label);
}

function sameColorValue(orig: FieldColorValue, draft: ColorDraft): boolean {
  if (draft.mode === "other") return orig === "other";
  if (draft.mode === "transparent") return orig === "transparent";
  if (orig === "transparent" || orig === "other") return false;
  const rgb = hexToRgb(draft.hex);
  return rgb !== null && sameRgb(orig.rgb, rgb);
}

function sameTextColorValue(orig: FieldTextColorValue, draft: TextColorDraft): boolean {
  if (draft.mode === "other") return orig === "other";
  if (orig === "other") return false;
  const rgb = hexToRgb(draft.hex);
  return rgb !== null && sameRgb(orig.rgb, rgb);
}

function toFieldColor(draft: ColorDraft): FieldColor | undefined {
  if (draft.mode === "other") return undefined;
  if (draft.mode === "transparent") return "transparent";
  const rgb = hexToRgb(draft.hex);
  return rgb ? { rgb } : undefined;
}

/**
 * Validates `draft` against `original` and known fields on the same page.
 * Returns the first human-readable error message, or `null` when valid.
 */
export function validateFieldDraft(
  original: EditableFormField,
  draft: FieldDraft,
  pageFields: readonly EditableFormField[],
): string | null {
  const err = strings.forms.editMode.errors;

  // Name validation (only if user changed it, or if user is attempting to submit an invalid name).
  if (draft.name !== original.name) {
    if (draft.name.trim().length === 0) return err.nameEmpty;
    if (draft.name.includes(".")) return err.nameDot;
    if (FORBIDDEN_LINE_RE.test(draft.name)) return err.nameControl;
    if (utf8Bytes(draft.name) > LIMITS.maxFieldNameBytes) {
      return err.nameTooLong(LIMITS.maxFieldNameBytes);
    }
    const candidateFull = fullNameOf(original.ancestorPrefix, draft.name);
    const conflict = pageFields.some(
      (other) =>
        other.group !== original.group &&
        fullNameOf(other.ancestorPrefix, other.name) === candidateFull,
    );
    if (conflict) return err.nameDuplicate;
  }

  if (draft.tooltip !== original.tooltip && utf8Bytes(draft.tooltip) > LIMITS.maxFieldTooltipBytes) {
    return err.tooltipTooLong(LIMITS.maxFieldTooltipBytes);
  }

  // Border width
  const bwTrimmed = draft.borderWidth.trim();
  const bwChanged =
    original.borderWidth === null
      ? bwTrimmed !== ""
      : bwTrimmed === "" || Number(bwTrimmed) !== original.borderWidth;
  if (bwChanged) {
    const num = Number(bwTrimmed);
    if (
      bwTrimmed === "" ||
      !Number.isFinite(num) ||
      num < LIMITS.minFieldBorderWidthPt ||
      num > LIMITS.maxFieldBorderWidthPt
    ) {
      return err.borderWidthRange(LIMITS.minFieldBorderWidthPt, LIMITS.maxFieldBorderWidthPt);
    }
  }

  // Font size (non-signature only)
  if (original.kind !== "signature") {
    const fsTrimmed = draft.fontSize.trim();
    const fsChanged =
      original.fontSize === null
        ? fsTrimmed !== ""
        : fsTrimmed === "" || Number(fsTrimmed) !== original.fontSize;
    if (fsChanged) {
      const num = Number(fsTrimmed);
      const ok =
        fsTrimmed !== "" &&
        Number.isFinite(num) &&
        (num === 0 || (num >= LIMITS.minFieldFontSizePt && num <= LIMITS.maxFieldFontSizePt));
      if (!ok) {
        return err.fontSizeRange(LIMITS.minFieldFontSizePt, LIMITS.maxFieldFontSizePt);
      }
    }
  }

  // Text-specific validation
  if (original.kind === "text") {
    let effMaxLen: number | null =
      original.maxLen === "unlimited" || original.maxLen === "other" ? null : original.maxLen.limit;
    const mlTrimmed = draft.maxLen.trim();
    const mlChanged =
      original.maxLen === "other"
        ? draft.maxLenTouched && mlTrimmed !== ""
        : original.maxLen === "unlimited"
          ? mlTrimmed !== ""
          : mlTrimmed !== String(original.maxLen.limit);
    if (mlChanged) {
      if (mlTrimmed === "") {
        effMaxLen = null;
      } else {
        const parsed = Number(mlTrimmed);
        if (!Number.isInteger(parsed) || parsed < 1 || parsed > LIMITS.maxFieldMaxLen) {
          return err.maxLenRange(LIMITS.maxFieldMaxLen);
        }
        effMaxLen = parsed;
      }
    }
    if (draft.comb && (draft.multiline || effMaxLen === null)) {
      return err.combNeedsMaxLen;
    }
    if (!original.password && draft.defaultValue !== original.defaultValue) {
      if (!draft.multiline && draft.defaultValue.includes("\n")) {
        return err.defaultNewline;
      }
      if (utf8Bytes(draft.defaultValue) > LIMITS.maxFieldValueBytes) {
        return err.defaultTooLong(LIMITS.maxFieldValueBytes);
      }
      if (effMaxLen !== null && Array.from(draft.defaultValue).length > effMaxLen) {
        return err.defaultExceedsMaxLen(effMaxLen);
      }
    }
  }

  // Checkbox / Radio export value
  if (original.kind === "checkbox" || original.kind === "radio") {
    const expChanged =
      original.exportValue === null
        ? draft.exportValueTouched || draft.exportValue !== ""
        : draft.exportValue !== original.exportValue;
    if (expChanged) {
      if (draft.exportValue.trim().length === 0) return err.exportEmpty;
      if (draft.exportValue === "Off") return err.exportOff;
      if (FORBIDDEN_LINE_RE.test(draft.exportValue)) return err.exportControl;
      if (utf8Bytes(draft.exportValue) > LIMITS.maxFieldNameBytes) {
        return err.exportTooLong(LIMITS.maxFieldNameBytes);
      }
    }
  }

  // Combo / List options & default value
  if (original.kind === "combo" || original.kind === "list") {
    if (draft.options.length > LIMITS.maxFieldOptions) {
      return err.tooManyOptions(LIMITS.maxFieldOptions);
    }
    for (const opt of draft.options) {
      if (utf8Bytes(opt.value) > LIMITS.maxTextBytes || utf8Bytes(opt.label) > LIMITS.maxTextBytes) {
        return err.optionTooLong(LIMITS.maxTextBytes);
      }
    }
    if (draft.defaultValue !== original.defaultValue || !optionsEqual(draft.options, original.options)) {
      if (draft.defaultValue.includes("\n")) return err.defaultNewline;
      if (utf8Bytes(draft.defaultValue) > LIMITS.maxFieldValueBytes) {
        return err.defaultTooLong(LIMITS.maxFieldValueBytes);
      }
      const effEditable = original.kind === "combo" && draft.editable;
      if (
        draft.defaultValue !== "" &&
        !effEditable &&
        !draft.options.some((opt) => opt.value === draft.defaultValue)
      ) {
        return err.defaultNotInOptions;
      }
    }
  }

  return null;
}

/**
 * Builds a minimal [`FieldPropertiesPatch`] containing ONLY properties that actually changed
 * relative to `original`. Unchanged or untouched "other" values are omitted.
 */
export function buildFieldPropertiesPatch(
  original: EditableFormField,
  draft: FieldDraft,
): FieldPropertiesPatch {
  const patch: FieldPropertiesPatch = {};

  if (draft.name !== original.name) patch.name = draft.name;
  if (draft.tooltip !== original.tooltip) patch.tooltip = draft.tooltip;
  if (draft.readOnly !== original.readOnly) patch.readOnly = draft.readOnly;
  if (draft.required !== original.required) patch.required = draft.required;
  if (draft.print !== original.print) patch.print = draft.print;
  if (draft.hidden !== original.hidden) patch.hidden = draft.hidden;

  if (!sameColorValue(original.borderColor, draft.borderColor)) {
    const color = toFieldColor(draft.borderColor);
    if (color !== undefined) patch.borderColor = color;
  }
  if (!sameColorValue(original.backgroundColor, draft.backgroundColor)) {
    const color = toFieldColor(draft.backgroundColor);
    if (color !== undefined) patch.backgroundColor = color;
  }

  const bwTrimmed = draft.borderWidth.trim();
  if (bwTrimmed !== "") {
    const num = Number(bwTrimmed);
    if (Number.isFinite(num) && num !== original.borderWidth) {
      patch.borderWidth = num;
    }
  }

  if (draft.borderStyle !== "other" && draft.borderStyle !== original.borderStyle) {
    patch.borderStyle = draft.borderStyle;
  }

  if (original.kind !== "signature") {
    if (draft.font !== "other" && draft.font !== original.font) {
      patch.font = draft.font;
    }
    const fsTrimmed = draft.fontSize.trim();
    if (fsTrimmed !== "") {
      const num = Number(fsTrimmed);
      if (Number.isFinite(num) && num !== original.fontSize) {
        patch.fontSize = num;
      }
    }
    if (!sameTextColorValue(original.textColor, draft.textColor) && draft.textColor.mode === "rgb") {
      const rgb = hexToRgb(draft.textColor.hex);
      if (rgb) patch.textColor = rgb;
    }
  }

  if (original.kind === "text") {
    if (!original.password && draft.defaultValue !== original.defaultValue) {
      patch.defaultValue = draft.defaultValue;
    }
    if (draft.multiline !== original.multiline) patch.multiline = draft.multiline;
    const mlTrimmed = draft.maxLen.trim();
    let nextMaxLen: FieldMaxLen | undefined;
    if (original.maxLen === "other") {
      if (draft.maxLenTouched) {
        if (mlTrimmed === "") nextMaxLen = "unlimited";
        else if (Number.isInteger(Number(mlTrimmed))) nextMaxLen = { limit: Number(mlTrimmed) };
      }
    } else if (original.maxLen === "unlimited") {
      if (mlTrimmed !== "" && Number.isInteger(Number(mlTrimmed))) {
        nextMaxLen = { limit: Number(mlTrimmed) };
      }
    } else {
      if (mlTrimmed === "") nextMaxLen = "unlimited";
      else if (Number(mlTrimmed) !== original.maxLen.limit && Number.isInteger(Number(mlTrimmed))) {
        nextMaxLen = { limit: Number(mlTrimmed) };
      }
    }
    if (nextMaxLen !== undefined) patch.maxLen = nextMaxLen;
    if (draft.comb !== original.comb) patch.comb = draft.comb;
    if (draft.align !== "other" && draft.align !== original.align) patch.align = draft.align;
    if (draft.doNotScroll !== original.doNotScroll) patch.doNotScroll = draft.doNotScroll;
    if (draft.doNotSpellCheck !== original.doNotSpellCheck) {
      patch.doNotSpellCheck = draft.doNotSpellCheck;
    }
  }

  if (original.kind === "checkbox" || original.kind === "radio") {
    const expChanged =
      original.exportValue === null
        ? draft.exportValueTouched && draft.exportValue !== ""
        : draft.exportValue !== original.exportValue;
    if (expChanged) patch.exportValue = draft.exportValue;
    if (draft.checked !== original.checked) patch.checked = draft.checked;
  }

  if (original.kind === "combo" || original.kind === "list") {
    if (!optionsEqual(draft.options, original.options)) {
      patch.options = draft.options.map((o) => ({ value: o.value, label: o.label }));
    }
    if (original.kind === "combo" && draft.editable !== original.editable) {
      patch.editable = draft.editable;
    }
    if (draft.defaultValue !== original.defaultValue) {
      patch.defaultValue = draft.defaultValue;
    }
  }

  return patch;
}

export function isPatchEmpty(patch: FieldPropertiesPatch): boolean {
  return Object.keys(patch).length === 0;
}

/**
 * Sorts a page's editable fields top-to-bottom, then left-to-right (ADR 0030 "依位置排序").
 * Clusters fields whose top edge `y0` lies within 6 pt of the row's start so slightly misaligned
 * fields on the same visual row still order cleanly left-to-right with strict transitivity.
 */
export function sortFieldsByPosition(fields: readonly EditableFormField[]): FieldId[] {
  const ROW_TOLERANCE_PT = 6;
  const byY = fields
    .map((field, index) => ({ field, index }))
    .sort((a, b) => a.field.rect.y0 - b.field.rect.y0 || a.field.rect.x0 - b.field.rect.x0 || a.index - b.index);

  const rows: (typeof byY)[] = [];
  for (const item of byY) {
    const lastRow = rows.at(-1);
    if (!lastRow || item.field.rect.y0 - lastRow[0]!.field.rect.y0 > ROW_TOLERANCE_PT) {
      rows.push([item]);
    } else {
      lastRow.push(item);
    }
  }

  const ordered: FieldId[] = [];
  for (const row of rows) {
    row.sort((a, b) => a.field.rect.x0 - b.field.rect.x0 || a.field.rect.y0 - b.field.rect.y0 || a.index - b.index);
    for (const item of row) ordered.push(item.field.id);
  }
  return ordered;
}

/** Moves a field by `(dxPt, dyPt)` in screen directions (works across all rotations). */
export function keyboardMoveFieldRect(
  rect: Rect,
  dxScreenPt: number,
  dyScreenPt: number,
  page: PageSize,
  rotation: Rotation,
  box: PageBox,
): Rect {
  const pixelsPerPoint = box.width / displayedSize(page, rotation).widthPt;
  const area = rectToBox(rect, page, rotation, box);
  const nextBox = moved(area, dxScreenPt * pixelsPerPoint, dyScreenPt * pixelsPerPoint);
  return keptOnPage(rectOfBox(nextBox, page, rotation, box), page);
}

/** Resizes a field by `(dwScreenPt, dhScreenPt)` on screen right/bottom edge (works across all rotations). */
export function keyboardResizeFieldRect(
  rect: Rect,
  dwScreenPt: number,
  dhScreenPt: number,
  page: PageSize,
  rotation: Rotation,
  box: PageBox,
): Rect {
  const pixelsPerPoint = box.width / displayedSize(page, rotation).widthPt;
  const leastPx = LIMITS.minFieldSidePt * pixelsPerPoint;
  const area: Box = rectToBox(rect, page, rotation, box);
  const resized =
    dwScreenPt !== 0
      ? dragged(area, "e", dwScreenPt * pixelsPerPoint, 0, leastPx, false)
      : dragged(area, "s", 0, dhScreenPt * pixelsPerPoint, leastPx, false);
  const raw = rectOfBox(resized, page, rotation, box);
  // Clamp each edge to page bounds while keeping minimum side length.
  const x0 = Math.max(0, Math.min(raw.x0, page.widthPt - LIMITS.minFieldSidePt));
  const y0 = Math.max(0, Math.min(raw.y0, page.heightPt - LIMITS.minFieldSidePt));
  const x1 = Math.max(x0 + LIMITS.minFieldSidePt, Math.min(raw.x1, page.widthPt));
  const y1 = Math.max(y0 + LIMITS.minFieldSidePt, Math.min(raw.y1, page.heightPt));
  return { x0, y0, x1, y1 };
}
