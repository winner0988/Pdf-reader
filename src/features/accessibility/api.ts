// Main-process command for read-only PDF accessibility checks (B8-04, #834).

import { invoke } from "@tauri-apps/api/core";

import type { AccessibilityReport, DocumentId } from "@/ipc/generated/contract";

export type AccessibilityCheckApi = {
  /** Runs the ten read-only accessibility checks on the currently open document. */
  checkAccessibility(doc: DocumentId): Promise<AccessibilityReport>;
};

export const defaultAccessibilityCheckApi: AccessibilityCheckApi = {
  checkAccessibility: (doc) => invoke("check_accessibility", { doc }),
};
