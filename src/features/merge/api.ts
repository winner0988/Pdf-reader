// Merging multiple PDFs into a new file with one bookmark per source (B5-03, #440, ADR 0032).
// Paths never cross into the WebView: the main process owns the file dialogs and runs a dedicated
// sandboxed worker for the duration of the merge dialog.

import { Channel, invoke } from "@tauri-apps/api/core";

import type {
  MergeAddOutcome,
  MergeProgressEvent,
  MergeRemoveArgs,
  MergeResult,
  MergeRunArgs,
  MergeSourceId,
  MergeUnlockArgs,
} from "@/ipc/generated/contract";

export type MergeApi = {
  /** Starts a fresh merge session with a dedicated sandboxed worker. */
  start(): Promise<void>;
  /** Shows the system multi-select PDF open dialog and prepares the chosen files. `null` if cancelled. */
  addSources(): Promise<MergeAddOutcome | null>;
  /** Supplies a password for the pending encrypted file, or `null` to skip it and continue the queue. */
  unlockSource(password: string | null): Promise<MergeAddOutcome>;
  /** Removes one source by id and frees its copy in the worker. */
  removeSource(source: MergeSourceId): Promise<void>;
  /**
   * Asks where to save, appends each source in order with progress updates, writes the merged PDF,
   * and opens it in a new tab. `null` if the Save dialog was cancelled.
   */
  runMerge(
    args: MergeRunArgs,
    onProgress: (event: MergeProgressEvent) => void,
  ): Promise<MergeResult | null>;
  /** Cancels an in-progress merge between sources, or closes an idle session and stops its worker. */
  cancel(): Promise<void>;
};

export const tauriMergeApi: MergeApi = {
  start: () => invoke<void>("start_merge_pdfs"),
  addSources: () => invoke<MergeAddOutcome | null>("add_merge_sources"),
  unlockSource: (password) =>
    invoke<MergeAddOutcome>("unlock_merge_source", {
      args: { password } satisfies MergeUnlockArgs,
    }),
  removeSource: (source) =>
    invoke<void>("remove_merge_source", {
      args: { source } satisfies MergeRemoveArgs,
    }),
  runMerge: (args, onProgress) => {
    const channel = new Channel<MergeProgressEvent>();
    channel.onmessage = onProgress;
    return invoke<MergeResult | null>("run_merge_pdfs", {
      args,
      onProgress: channel,
    });
  },
  cancel: () => invoke<void>("cancel_merge_pdfs"),
};
