import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import type { SavingApi } from "@/features/saving/api";
import { editFailure } from "@/features/saving/messages";
import { demoDocument } from "@/features/shell/demo";
import type { SignatureView } from "@/features/signatures/useSignatures";
import type { ShellState } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import { strings } from "@/i18n";
import { strings as en } from "@/i18n/en";
import { strings as zhTw } from "@/i18n/zh-TW";
import type { SaveResult } from "@/ipc/generated/contract";

const t = strings.saving;

function fakeSavingApi(overrides: Partial<SavingApi> = {}) {
  return {
    save: vi.fn<SavingApi["save"]>(() => Promise.resolve({ incremental: false, redaction: null })),
    saveAs: vi.fn<SavingApi["saveAs"]>(() => Promise.resolve({ incremental: false, redaction: null })),
    closeWindow: vi.fn<SavingApi["closeWindow"]>(() => Promise.resolve()),
    privacyExport: vi.fn<SavingApi["privacyExport"]>(() => Promise.resolve(true)),
    encryptCopy: vi.fn<SavingApi["encryptCopy"]>(() => Promise.resolve(true)),
    decryptCopy: vi.fn<SavingApi["decryptCopy"]>(() => Promise.resolve(true)),
    pageMarksCopy: vi.fn<SavingApi["pageMarksCopy"]>(() => Promise.resolve(true)),
    compressImages: vi.fn<SavingApi["compressImages"]>(() => Promise.resolve(null)),
    ...overrides,
  } satisfies SavingApi;
}

function renderShell(api: SavingApi, unsaved: boolean, signatures?: SignatureView) {
  const state: ShellState = { kind: "open", document: { ...demoDocument, doc: 5, unsaved } };
  const user = userEvent.setup();
  render(<ReaderShell state={state} onOpen={vi.fn()} loadingDelayMs={0} savingApi={api} signatures={signatures} />);
  return { user };
}

async function menuItem(user: ReturnType<typeof userEvent.setup>, name: string) {
  await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
  // From the start: "加密並另存新檔…" (B2-15) ends as "另存新檔…" does.
  return screen.findByRole("menuitem", { name: new RegExp(`^${name}`) });
}

const statusText = () => screen.getByRole("contentinfo").textContent ?? "";

describe("saving (B2-02)", () => {
  it("offers saving only with unsaved changes; Ctrl+S saves and says so", async () => {
    const api = fakeSavingApi();
    const { user } = renderShell(api, true);

    expect(await menuItem(user, strings.menu.save)).not.toHaveAttribute("aria-disabled", "true");
    await user.keyboard("{Escape}");
    await user.keyboard("{Control>}s{/Control}");
    expect(api.save).toHaveBeenCalledWith(5);
    await waitFor(() => expect(statusText()).toContain(t.saved));
    expect(screen.getByRole("status").querySelector("svg")).toHaveClass("text-primary");
  });

  it("has nothing to save without changes", async () => {
    const api = fakeSavingApi();
    const { user } = renderShell(api, false);

    expect(await menuItem(user, strings.menu.save)).toHaveAttribute("aria-disabled", "true");
    await user.keyboard("{Escape}");
    await user.keyboard("{Control>}s{/Control}");
    expect(api.save).not.toHaveBeenCalled();
  });

  it("says when a signed document's changes were appended", async () => {
    const api = fakeSavingApi({ save: vi.fn(() => Promise.resolve({ incremental: true, redaction: null })) });
    const { user } = renderShell(api, true);

    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(statusText()).toContain(t.savedIncremental));
    expect(screen.getByRole("status").querySelector("svg")).toBeNull();
  });

  it("warns in both languages that deleted content stays in a file saved by appending", () => {
    for (const text of [zhTw.saving.savedIncremental, zhTw.saving.savedIncrementalCertified]) {
      expect(text).toContain("刪除的內容仍會留在檔案中");
    }
    for (const text of [en.saving.savedIncremental, en.saving.savedIncrementalCertified]) {
      expect(text).toContain("deleted content remains in the file");
    }
  });

  it("does not promise that the signature of a certified document is kept", async () => {
    const api = fakeSavingApi({ save: vi.fn(() => Promise.resolve({ incremental: true, redaction: null })) });
    const { user } = renderShell(api, true, {
      status: "ready",
      report: {
        signatures: [
          {
            status: "valid",
            signerTrusted: false,
            reason: null,
            fieldName: "Signature1",
            signer: "Test signer",
            claimedTime: null,
            certification: "fillForms",
          },
        ],
        truncated: false,
        hasDocMdp: true,
      },
    });

    await user.keyboard("{Control>}s{/Control}");
    await waitFor(() => expect(statusText()).toContain(t.savedIncrementalCertified));
    expect(screen.getByRole("status").querySelector("svg")).toBeNull();
  });

  it.each([
    [
      "verified when page text and alternate text are clean",
      { places: 0, altTextPlaces: 0, altTextUnchecked: false },
      t.redactionVerified,
      true,
    ],
    [
      "page text still has removed words",
      { places: 2, altTextPlaces: 0, altTextUnchecked: false },
      t.redactionFailed(2),
      false,
    ],
    [
      "alternate text failed verification (may still contain redacted content)",
      { places: 0, altTextPlaces: 1, altTextUnchecked: false },
      t.redactionAltTextFailed(1),
      false,
    ],
    [
      "alternate text hit a traversal or size limit",
      { places: 0, altTextPlaces: 0, altTextUnchecked: true },
      t.redactionAltTextUnchecked,
      false,
    ],
    [
      "both page text and alternate text failed",
      { places: 2, altTextPlaces: 1, altTextUnchecked: false },
      t.redactionCombinedFailed(2, 1, false),
      false,
    ],
    [
      "page text failed and alternate text was unchecked",
      { places: 1, altTextPlaces: 0, altTextUnchecked: true },
      t.redactionCombinedFailed(1, 0, true),
      false,
    ],
    [
      "alternate text had matches and also hit a limit",
      { places: 0, altTextPlaces: 3, altTextUnchecked: true },
      t.redactionCombinedFailed(0, 3, true),
      false,
    ],
    [
      "all three checks failed",
      { places: 2, altTextPlaces: 1, altTextUnchecked: true },
      t.redactionCombinedFailed(2, 1, true),
      false,
    ],
  ])(
    "after redacting, distinguishes each verification outcome (%s, B2-20)",
    async (_label, redaction, message, tick) => {
      const api = fakeSavingApi({
        save: vi.fn(() => Promise.resolve({ incremental: false, redaction })),
      });
      const { user } = renderShell(api, true);
      await user.keyboard("{Control>}s{/Control}");
      await waitFor(() => expect(statusText()).toContain(message));
      expect(statusText()).not.toContain(t.saved);
      if (tick) {
        expect(screen.getByRole("status").querySelector("svg")).toHaveClass("text-primary");
      } else {
        expect(screen.getByRole("status").querySelector("svg")).toBeNull();
      }
    },
  );

  it("uses non-definitive wording for alternate-text verification failures", () => {
    expect(t.redactionAltTextFailed(1)).toContain("可能還含有被遮蔽的內容");
    expect(t.redactionAltTextFailed(1)).not.toContain("還有被遮蔽的字");
    expect(t.redactionCombinedFailed(0, 1, false)).toContain("還有 1 處可能含有被遮蔽的內容");
    expect(t.redactionCombinedFailed(0, 1, false)).not.toContain("被遮蔽的字");
  });

  it("saves as another file from the menu and Ctrl+Shift+S; a closed dialog changes nothing", async () => {
    let answer: (result: SaveResult | null) => void = () => {};
    const api = fakeSavingApi({
      saveAs: vi.fn(() => new Promise<SaveResult | null>((resolve) => (answer = resolve))),
    });
    const { user } = renderShell(api, false);

    await user.click(await menuItem(user, strings.menu.saveAs));
    expect(api.saveAs).toHaveBeenCalledWith(5);
    await act(() => answer(null));
    expect(statusText()).not.toContain(t.saved);

    await user.keyboard("{Control>}{Shift>}s{/Shift}{/Control}");
    expect(api.saveAs).toHaveBeenCalledTimes(2);
    await act(() => answer({ incremental: false, redaction: null }));
    expect(statusText()).toContain(t.saved);
  });

  it("explains a failed save, keeps the changes and offers saving a copy", async () => {
    const api = fakeSavingApi({
      save: vi.fn(() => Promise.reject({ code: "changedOnDisk", message: "" })),
    });
    const { user } = renderShell(api, true);

    await user.keyboard("{Control>}s{/Control}");
    const dialog = await screen.findByRole("dialog", { name: t.failedTitle });
    expect(dialog).toHaveTextContent(strings.error.messages.changedOnDisk);
    expect(dialog).toHaveTextContent(t.keptChanges);
    await user.click(within(dialog).getByRole("button", { name: t.saveAs }));
    expect(api.saveAs).toHaveBeenCalledWith(5);
    await waitFor(() => expect(screen.queryByRole("dialog", { name: t.failedTitle })).not.toBeInTheDocument());
  });

  it("says how to save again a signed document whose password the app does not have", async () => {
    const api = fakeSavingApi({
      save: vi.fn(() => Promise.reject({ code: "encrypted", message: "" })),
    });
    const { user } = renderShell(api, true);

    await user.keyboard("{Control>}s{/Control}");
    const dialog = await screen.findByRole("dialog", { name: t.failedTitle });
    expect(dialog).toHaveTextContent(t.passwordAgain);
    expect(dialog).toHaveTextContent(t.keptChanges);
    expect(within(dialog).queryByRole("button", { name: t.saveAs })).not.toBeInTheDocument();
  });

  it("says that a damaged file was left as it is, and not that the changes are kept", async () => {
    const api = fakeSavingApi({ save: vi.fn(() => Promise.reject({ code: "damaged", message: "" })) });
    const { user } = renderShell(api, true);

    await user.keyboard("{Control>}s{/Control}");
    const dialog = await screen.findByRole("dialog", { name: t.failedTitle });
    expect(dialog).toHaveTextContent(strings.error.messages.damaged);
    expect(dialog).not.toHaveTextContent(t.keptChanges);
    expect(within(dialog).queryByRole("button", { name: t.saveAs })).not.toBeInTheDocument();
  });

  it("gives the reason an edit was not made when there is one to act on", () => {
    expect(editFailure({ code: "damaged" }, "other")).toBe(strings.error.messages.damaged);
    expect(editFailure({ code: "limitExceeded" }, "other")).toBe(strings.pages.saveFirst);
    expect(editFailure({ code: "internal" }, "other")).toBe("other");
    expect(editFailure(new Error("no code"), "other")).toBe("other");
  });

  it("never lets Ctrl+S save the page itself, even with no document", () => {
    render(<ReaderShell state={{ kind: "empty" }} onOpen={vi.fn()} loadingDelayMs={0} />);
    const handled = !fireEvent.keyDown(window, { key: "s", ctrlKey: true });
    expect(handled).toBe(true);
  });
});
