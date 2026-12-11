// Layer (OCG) IPC commands (B5-05, Issue #442).

import { invoke } from "@tauri-apps/api/core";

import type { DocumentId, LayersResult } from "@/ipc/generated/contract";

export type LayersApi = {
  getLayers(doc: DocumentId): Promise<LayersResult>;
  toggleLayer(doc: DocumentId, index: number): Promise<LayersResult>;
};

export const tauriLayersApi: LayersApi = {
  getLayers: (doc) => invoke<LayersResult>("get_layers", { doc }),
  toggleLayer: (doc, index) => invoke<LayersResult>("toggle_layer", { args: { doc, index } }),
};
