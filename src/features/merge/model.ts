// Pure state helpers for multi-PDF merge (B5-03, #440, ADR 0032):
// bookmark title validation, list reordering, and live warning recalculation matching the worker's
// `build_merged_outline` budget and depth rules.

import { cleanTitle } from "@/features/outline/tree";
import { LIMITS, type MergeSourceId, type MergeSourceItem } from "@/ipc/generated/contract";

export type MergeListEntry = {
  source: MergeSourceItem;
  title: string;
};

export type TitleError = "blank" | "tooLong" | null;

const utf8Encoder = new TextEncoder();

/** Cleans and validates one source's bookmark title against the main-process rules. */
export function validateBookmarkTitle(raw: string): { cleaned: string; error: TitleError } {
  const cleaned = cleanTitle(raw);
  if (cleaned.length === 0) return { cleaned, error: "blank" };
  if (utf8Encoder.encode(cleaned).length > LIMITS.maxTextBytes) {
    return { cleaned, error: "tooLong" };
  }
  return { cleaned, error: null };
}

/** Moves the entry at `fromIndex` to `toIndex`, returning a new array (or the same array if no-op). */
export function moveEntry(
  entries: readonly MergeListEntry[],
  fromIndex: number,
  toIndex: number,
): MergeListEntry[] {
  if (
    fromIndex === toIndex ||
    fromIndex < 0 ||
    toIndex < 0 ||
    fromIndex >= entries.length ||
    toIndex >= entries.length
  ) {
    return [...entries];
  }
  const next = [...entries];
  const [moved] = next.splice(fromIndex, 1);
  next.splice(toIndex, 0, moved!);
  return next;
}

/** Moves the entry with `draggedId` to the position of `targetId`. */
export function reorderByIds(
  entries: readonly MergeListEntry[],
  draggedId: MergeSourceId,
  targetId: MergeSourceId,
): MergeListEntry[] {
  const fromIndex = entries.findIndex((e) => e.source.id === draggedId);
  const toIndex = entries.findIndex((e) => e.source.id === targetId);
  return moveEntry(entries, fromIndex, toIndex);
}

export type MergeWarnings = {
  encryptedNames: string[];
  signedNames: string[];
  sensitiveNames: string[];
  layerNames: string[];
  droppedOutlineNames: string[];
  totalPages: number;
  exceedsMaxPages: boolean;
};

/**
 * Computes all merge warnings in the current source order, mirroring `build_merged_outline`
 * in `crates/pdf_worker/src/engine/outline.rs` so dropped-outline warnings update immediately
 * whenever sources are added, removed, reordered, or `includeSourceBookmark` is toggled.
 */
export function computeMergeWarnings(
  entries: readonly MergeListEntry[],
  includeSourceBookmark: boolean,
): MergeWarnings {
  let remaining = LIMITS.maxOutlineItems;
  const depthOffset = includeSourceBookmark ? 1 : 0;
  const maxSourceDepth = LIMITS.maxOutlineDepth - depthOffset;

  const encryptedNames: string[] = [];
  const signedNames: string[] = [];
  const sensitiveNames: string[] = [];
  const layerNames: string[] = [];
  const droppedOutlineNames: string[] = [];
  let totalPages = 0;

  entries.forEach(({ source }, index) => {
    totalPages += source.pages;
    if (source.encrypted) encryptedNames.push(source.displayName);
    if (source.signed) signedNames.push(source.displayName);
    if (source.sensitive) sensitiveNames.push(source.displayName);
    if (source.hasLayers) layerNames.push(source.displayName);

    if (includeSourceBookmark && remaining > 0) {
      remaining -= 1;
    }

    const reservedForLater = includeSourceBookmark
      ? Math.max(0, entries.length - (index + 1))
      : 0;
    const budget = Math.max(0, remaining - reservedForLater);
    const hasOwnOutline = source.outlineItems > 0 || source.outlineTruncated;
    const fits =
      !source.outlineTruncated &&
      source.outlineItems <= budget &&
      (source.outlineItems === 0 || source.outlineMaxDepth <= maxSourceDepth);

    if (fits) {
      remaining -= source.outlineItems;
    } else if (hasOwnOutline) {
      droppedOutlineNames.push(source.displayName);
    }
  });

  return {
    encryptedNames,
    signedNames,
    sensitiveNames,
    layerNames,
    droppedOutlineNames,
    totalPages,
    exceedsMaxPages: totalPages > LIMITS.maxPageCount,
  };
}
