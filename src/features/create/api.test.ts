import { invoke } from "@tauri-apps/api/core";
import { beforeEach, expect, it, vi } from "vitest";

import { tauriCreateApi } from "@/features/create/api";
import type { BlankDocument } from "@/ipc/generated/contract";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(() => Promise.resolve(null)) }));

beforeEach(() => vi.mocked(invoke).mockClear());

const blank: BlankDocument = { size: "a4", orientation: "portrait", pages: 3 };

it.each([
  ["files", () => tauriCreateApi.createPdf(), { from: "files" }],
  ["blank pages", () => tauriCreateApi.createBlankPdf(blank), { from: "blank", document: blank }],
  ["the clipboard", () => tauriCreateApi.createPdfFromClipboard(), { from: "clipboard" }],
])("asks the main process for a PDF of %s", async (_, create, args) => {
  await create();
  expect(vi.mocked(invoke).mock.calls).toEqual([["create_pdf", { args }]]);
});
