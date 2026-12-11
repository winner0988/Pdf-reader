// View model of the reader shell. Contract types come from crates/ipc_contract through the
// generated src/ipc/generated/contract.ts.

import type { OutlineView } from "@/features/outline/tree";
import type {
  DocumentId,
  DocumentPermissions,
  ErrorCode,
  FindingKind,
  PageSize,
  Recovery,
  SecurityFinding,
} from "@/ipc/generated/contract";

export type { DocumentPermissions, ErrorCode, FindingKind, PageSize, Recovery, SecurityFinding };

export type ShellDocument = {
  /** Main-process id for rendering; absent for demo data. */
  doc?: DocumentId;
  /** File name only, never a path. */
  displayName: string;
  pages: PageSize[];
  /** Demo data only; real documents load their outline separately (ReaderShell's `outline`). */
  outline?: OutlineView;
  findings: SecurityFinding[];
  /** False when the worker's scan stopped at its budget: there may be more than `findings`. */
  scanComplete: boolean;
  /**
   * Web addresses of remote references (B3-08, ADR 0022), as the PDF has them: never loaded,
   * but each can be opened in the browser after the user confirms it, by its position here.
   */
  remoteAddresses?: string[];
  /** What the document's author allows (MVP-19). */
  permissions: DocumentPermissions;
  /** Changed since it was opened or last saved (B2-02). */
  unsaved?: boolean;
  /** Encrypted (MVP-16): it has no privacy export (B2-03). */
  encrypted?: boolean;
  /** An edit can be undone, or an undone one made again (B2-05). */
  canUndo?: boolean;
  canRedo?: boolean;
  /** Unsaved changes an earlier run of the app left for the file (B2-13). */
  recovery?: Recovery;
  /** The document has a form, not flattened (B2-09). */
  hasForm?: boolean;
  /** A password is remembered for the file (B2-26, ADR 0017): it can be forgotten. */
  passwordRemembered?: boolean;
  /** The file was opened with the remembered password, without the user typing one. */
  passwordRecalled?: boolean;
  /**
   * The file is marked as sensitive (B3-05, ADR 0004): copied text stays out of Windows' clipboard
   * history, and the file is not on the recent files list.
   */
  sensitive?: boolean;
  /** Page labels defined by the document (/PageLabels, B5-07). */
  pageLabels?: string[];
  /** Default-hidden OCG layers counted when the document opened (B5-05, #442). */
  hiddenLayerCount?: number;
  /** True when `/OCProperties` inspection hit the limit, so `hiddenLayerCount` is a lower bound. */
  hiddenLayersTruncated?: boolean;
  /**
   * The same while the tab shows the file it opened, through edits and saving (which give the
   * document a new `doc`, B2-02); a new one when a file is opened. Absent for demo data.
   */
  session?: number;
};

/** Whether two documents are the same opened file: an edit or saving (B2-02) changes the document, not the file. */
export function sameSession(a: ShellDocument | null, b: ShellDocument | null): boolean {
  return a === b || (a?.session !== undefined && a.session === b?.session);
}

export type ShellState =
  | { kind: "empty" }
  | { kind: "loading"; displayName: string }
  /**
   * An encrypted document waits for its password (MVP-16). `canRemember`: the user may ask for it
   * to be remembered; `rememberedFailed`: the remembered one did not open the file (B2-26).
   */
  | { kind: "password"; displayName: string; wrong: boolean; canRemember?: boolean; rememberedFailed?: boolean }
  | { kind: "error"; code: ErrorCode; displayName?: string }
  | { kind: "open"; document: ShellDocument };

/** Errors after which retrying can succeed (docs/ux/screen-map.md, section 2). */
export const RETRYABLE_ERRORS: ReadonlySet<ErrorCode> = new Set<ErrorCode>([
  "workerCrashed",
  "workerTimeout",
  "unreadable",
]);

export type Rotation = 0 | 90 | 180 | 270;

/** Zoom is either a percentage or a fit mode that follows the window size. */
export type Zoom = number | "fitWidth" | "fitPage";

export const ZOOM_LEVELS = [25, 33, 50, 67, 75, 90, 100, 110, 125, 150, 175, 200, 250, 300, 400, 500, 800];

/** Next zoom level in the given direction; fit modes step from the percentage they show. */
export function stepZoom(zoom: Zoom, direction: 1 | -1, fitPercent = 100): number {
  const current = typeof zoom === "number" ? zoom : fitPercent;
  if (direction === 1) {
    return ZOOM_LEVELS.find((level) => level > current) ?? ZOOM_LEVELS[ZOOM_LEVELS.length - 1]!;
  }
  return [...ZOOM_LEVELS].reverse().find((level) => level < current) ?? ZOOM_LEVELS[0]!;
}

export function rotate(rotation: Rotation, direction: 1 | -1): Rotation {
  return (((rotation + direction * 90) % 360) + 360) % 360 as Rotation;
}
