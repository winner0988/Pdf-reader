// Scanning pages from a WIA 2.0 scanner into a new PDF (B7-07, #689, ADR 0031).
// Paths never reach the frontend; raw image bytes are decoded only inside a dedicated sandboxed worker.

import { Channel, invoke } from "@tauri-apps/api/core";

import type {
  DocumentId,
  PagesSource,
  Rotation,
  ScanCreateResult,
  ScanEvent,
  ScanListResult,
  ScanPageId,
  ScanPageMoveArgs,
  ScanPageRemoveArgs,
  ScanPageRotateArgs,
  ScanStartArgs,
} from "@/ipc/generated/contract";

export type ScanApi = {
  listDevices(): Promise<ScanListResult>;
  startScan(args: ScanStartArgs, onEvent: (event: ScanEvent) => void): Promise<void>;
  cancelScan(): Promise<void>;
  removePage(page: ScanPageId): Promise<void>;
  rotatePage(page: ScanPageId, by: Rotation): Promise<Rotation>;
  movePage(page: ScanPageId, toIndex: number): Promise<void>;
  createPdf(): Promise<ScanCreateResult | null>;
  prepareInsert(doc: DocumentId): Promise<PagesSource>;
  closeSession(): Promise<void>;
};

export const tauriScanApi: ScanApi = {
  listDevices: () => invoke<ScanListResult>("scan_list_devices"),
  startScan: (args, onEvent) => {
    const channel = new Channel<ScanEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("scan_start", { args, onEvent: channel });
  },
  cancelScan: () => invoke<void>("scan_cancel"),
  removePage: (page) => invoke<void>("scan_remove_page", { args: { page } satisfies ScanPageRemoveArgs }),
  rotatePage: (page, by) => invoke<Rotation>("scan_rotate_page", { args: { page, by } satisfies ScanPageRotateArgs }),
  movePage: (page, toIndex) =>
    invoke<void>("scan_move_page", { args: { page, toIndex } satisfies ScanPageMoveArgs }),
  createPdf: () => invoke<ScanCreateResult | null>("scan_create_pdf"),
  prepareInsert: (doc) => invoke<PagesSource>("scan_prepare_insert", { doc }),
  closeSession: () => invoke<void>("scan_close_session"),
};
