// Signing a document (B3-06): what the user chooses, what is sent to the main process, and what is
// said when it does not work.

import { strings } from "@/i18n";
import {
  LIMITS,
  type CertificateDate,
  type Certification,
  type DocumentId,
  type EmptySignatureField,
  type ErrorCode,
  type PageCorner,
  type SignArgs,
  type SignCheck,
  type SignatureImageId,
  type SignaturePlace,
  type SigningKey,
  type StoreCertificate,
} from "@/ipc/generated/contract";

const t = strings.signing;

/** The corners offered, in reading order; the last is where a signature usually goes. */
export const CORNERS: readonly PageCorner[] = ["topLeft", "topRight", "bottomLeft", "bottomRight"];

/** The DocMDP certification levels offered, from strictest (`/P 1`) to most permissive (`/P 3`). */
export const CERTIFICATION_LEVELS: readonly Certification[] = [
  "noChanges",
  "fillForms",
  "fillFormsAndAnnotate",
];

export type SignForm = {
  /** On the page shown, in a corner; `null`: seen on no page. */
  corner: PageCorner | null;
  reason: string;
  /** Whether a saved signature picture accompanies the text (ignored when `corner` is `null`). */
  withPicture: boolean;
  /** Chosen saved signature picture, or `null` when none is selected. */
  signatureImage: SignatureImageId | null;
  /** Whether to certify the document with DocMDP (B9-03). */
  certify: boolean;
  /** DocMDP permission level when `certify` is true; defaults to `fillForms` (`/P 2`). */
  certifyLevel: Certification;
};

/** What is chosen when the dialog opens: a box in the bottom right corner of the page shown. */
export const DEFAULT_FORM: SignForm = {
  corner: "bottomRight",
  reason: "",
  withPicture: false,
  signatureImage: null,
  certify: false,
  certifyLevel: "fillForms",
};

/** Where the certificate is: in this computer's store (on a smart card, too), or in a file. */
export type Source = "store" | "file";

/** The certificates of `listed` that can sign now, in the order given. */
export function usable(listed: readonly StoreCertificate[]): StoreCertificate[] {
  return listed.filter((certificate) => certificate.problem === null);
}

/**
 * The certificate selected by default when the dialog opens: the last-used one if it is still
 * usable, otherwise the first usable certificate.
 */
export function defaultCertificate(signers: readonly StoreCertificate[]): StoreCertificate | null {
  return signers.find((certificate) => certificate.lastUsed) ?? signers[0] ?? null;
}

/** A certificate's day as dates are written here: `2030-05-14`. */
export function dateOf({ year, month, day }: CertificateDate): string {
  return `${year}-${String(month).padStart(2, "0")}-${String(day).padStart(2, "0")}`;
}

/** Where the user chose to place the signature: a new signature, or an existing empty field. */
export type SignTarget = { kind: "new" } | { kind: "field"; field: number };

/** The empty signature fields of `fields` that can be signed into, in the order given. */
export function usableFields(fields: readonly EmptySignatureField[]): EmptySignatureField[] {
  return fields.filter((field) => field.problem === null);
}

/**
 * Default signing target when the dialog opens (B9-02, #902): the first usable empty signature
 * field (ordered by page then top-to-bottom), or a new signature when none is usable.
 */
export function defaultTarget(fields: readonly EmptySignatureField[]): SignTarget {
  const first = usableFields(fields)[0];
  return first ? { kind: "field", field: first.field } : { kind: "new" };
}

/** Why the document cannot be signed, said when the dialog opens; nothing for one that can be. */
export const REFUSALS: Partial<Record<SignCheck["kind"], string>> = {
  encrypted: t.encrypted,
  unsaved: t.unsaved,
  certified: t.certified,
};

/** Whether `reason` is one the main process takes: at most `LIMITS.maxSigningReasonBytes` in UTF-8. */
export function reasonFits(reason: string): boolean {
  return new TextEncoder().encode(reason.trim()).length <= LIMITS.maxSigningReasonBytes;
}

/**
 * What is sent to sign: the page is 1-based here, 0-based there; a reason of spaces is none; the
 * time zone is this computer's, in minutes east of UTC.
 */
export function argsOf(
  doc: DocumentId,
  key: SigningKey,
  form: SignForm,
  page: number,
  target: SignTarget = { kind: "new" },
  fieldVisible = true,
  now: Date = new Date(),
): SignArgs {
  const reason = form.reason.trim();
  const signatureImage = form.withPicture && form.signatureImage !== null ? form.signatureImage : undefined;
  let place: SignaturePlace | null;
  if (target.kind === "field") {
    place =
      fieldVisible && signatureImage !== undefined
        ? { kind: "field", field: target.field, signatureImage }
        : { kind: "field", field: target.field };
  } else if (form.corner === null) {
    place = null;
  } else {
    place =
      signatureImage === undefined
        ? { kind: "corner", pageIndex: page - 1, corner: form.corner }
        : { kind: "corner", pageIndex: page - 1, corner: form.corner, signatureImage };
  }
  return {
    doc,
    key,
    place,
    reason: reason === "" ? null : reason,
    utcOffsetMinutes: -now.getTimezoneOffset(),
    certify: form.certify ? form.certifyLevel : null,
  };
}

/**
 * What the user is told when signing at `target` failed: never the password, and nothing was
 * written. Nothing when the user closed the window that asked for the PIN.
 */
export function failure(code: ErrorCode, target: SignTarget = { kind: "new" }): string | null {
  switch (code) {
    case "cancelled":
      return null;
    case "certificateUnreadable":
    case "certificateExpired":
    case "certificateNotYetValid":
    case "certificateNotForSigning":
    case "certificateUnavailable":
    case "signatureImageUnavailable":
    case "signatureTooLarge":
    case "signatureNotValid":
      return strings.error.messages[code];
    case "encrypted":
      return t.encrypted;
    case "notAllowed":
      return t.certified;
    case "corrupted":
      return t.repaired;
    case "invalidArgument":
      // The worker refuses a field that changed since the dialog listed it (#941).
      return target.kind === "field" ? t.chooseFieldAgain : t.chooseAgain;
    default:
      return t.failed;
  }
}
