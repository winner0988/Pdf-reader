// Suggested form fields of one page (B9-09, #929, ADR 0030): what the worker found, which of it the
// user keeps, and the one edit that adds it. Nothing is written before that edit.

import { useCallback, useEffect, useRef, useState } from "react";

import { defaultNewFieldProperties } from "@/features/forms/formEditModel";
import type { FormSource } from "@/features/forms/source";
import type { DetectedField, DocumentId, Edit, FormEditUnusable, NewField } from "@/ipc/generated/contract";

/** A box at least this high is for more than one line. */
const MULTILINE_HEIGHT_PT = 40;

export type DetectedFieldsReview = {
  doc: DocumentId;
  /** 0-based. */
  page: number;
  fields: readonly DetectedField[];
  /** The places in `fields` that are not to be added. */
  unticked: ReadonlySet<number>;
};

/** The field to make of a suggestion. The page already has its line or box, so the field has
 *  neither border nor background, and its text fits the place. */
export function newFieldOf(field: DetectedField): NewField {
  const height = field.rect.y1 - field.rect.y0;
  const multiline = field.kind === "text" && height >= MULTILINE_HEIGHT_PT;
  return {
    fieldKind: field.kind,
    rect: field.rect,
    properties: defaultNewFieldProperties(field.kind, {
      name: field.name,
      tooltip: field.label || undefined,
      borderColor: undefined,
      backgroundColor: undefined,
      borderWidth: 0,
      fontSize: multiline ? 12 : Math.max(6, Math.min(12, Math.floor(height * 0.7))),
      multiline,
    }),
  };
}

/** The edit that adds what is ticked; `null` if nothing is. */
export function addFieldsEdit(review: DetectedFieldsReview): Edit | null {
  const fields = review.fields.filter((_, at) => !review.unticked.has(at)).map(newFieldOf);
  return fields.length > 0 ? { kind: "addFields", page: review.page, fields } : null;
}

/** How looking for fields ended; `dropped` if the answer was no longer wanted. */
export type DetectionOutcome = "review" | "none" | "tooComplex" | "failed" | "dropped" | { unusable: FormEditUnusable };

/** Looks for fields and keeps the user's choice. `doc` is the document as it is now: suggestions
 *  for an earlier state of it are not shown, because its fields may be others. */
export function useFieldDetection(source: FormSource | undefined, doc: DocumentId | undefined) {
  const [review, setReview] = useState<DetectedFieldsReview | null>(null);
  const [detecting, setDetecting] = useState(false);
  // Counts up when an answer is no longer wanted.
  const wanted = useRef(0);
  // The document when an answer comes, which need not be the one that was asked about.
  const current = useRef(doc);
  useEffect(() => {
    current.current = doc;
  }, [doc]);

  const close = useCallback(() => {
    wanted.current += 1;
    setDetecting(false);
    setReview(null);
  }, []);

  const detect = async (page: number): Promise<DetectionOutcome> => {
    if (!source || doc === undefined) return "dropped";
    close();
    const asked = wanted.current;
    setDetecting(true);
    const result = await source.detectFields(doc, page).catch(() => null);
    if (wanted.current !== asked) return "dropped";
    setDetecting(false);
    if (current.current !== doc) return "dropped";
    if (result === null) return "failed";
    if (result === "tooComplex") return "tooComplex";
    if ("unusable" in result) return { unusable: result.unusable };
    if (result.found.length === 0) return "none";
    setReview({ doc, page, fields: result.found, unticked: new Set() });
    return "review";
  };

  const setTicked = (places: readonly number[], ticked: boolean) =>
    setReview((shown) => {
      if (!shown) return null;
      const unticked = new Set(shown.unticked);
      for (const at of places) {
        if (ticked) unticked.delete(at);
        else unticked.add(at);
      }
      return { ...shown, unticked };
    });

  return { review: review?.doc === doc ? review : null, detecting, detect, setTicked, close };
}
