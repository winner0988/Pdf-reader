// "Flatten annotations" (B12-01): asked first, applied as one edit, then saved as another file.
import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { ALL_PERMISSIONS } from "@/features/permissions/permissions";
import type { SavingApi } from "@/features/saving/api";
import { demoDocument } from "@/features/shell/demo";
import type { DocumentPermissions } from "@/features/shell/model";
import { ReaderShell } from "@/features/shell/ReaderShell";
import type { SignatureView } from "@/features/signatures/useSignatures";
import type { EditingApi } from "@/features/thumbnails/api";
import { strings } from "@/i18n";

const t = strings.annotations;
const name = new RegExp(t.flatten.replace("…", ""));

async function setup(permissions: DocumentPermissions = ALL_PERMISSIONS, signatures?: SignatureView) {
  const editing = {
    applyEdit: vi.fn<EditingApi["applyEdit"]>(() => Promise.resolve()),
    undo: vi.fn<EditingApi["undo"]>(() => Promise.resolve()),
    redo: vi.fn<EditingApi["redo"]>(() => Promise.resolve()),
    recover: vi.fn<EditingApi["recover"]>(() => Promise.resolve()),
    discardRecovered: vi.fn<EditingApi["discardRecovered"]>(() => Promise.resolve()),
  } satisfies EditingApi;
  const saving = {
    save: vi.fn<SavingApi["save"]>(() => Promise.resolve({ incremental: false, redaction: null })),
    saveAs: vi.fn<SavingApi["saveAs"]>(() => Promise.resolve(null)),
    closeWindow: vi.fn<SavingApi["closeWindow"]>(() => Promise.resolve()),
    privacyExport: vi.fn<SavingApi["privacyExport"]>(() => Promise.resolve(true)),
    encryptCopy: vi.fn<SavingApi["encryptCopy"]>(() => Promise.resolve(true)),
    decryptCopy: vi.fn<SavingApi["decryptCopy"]>(() => Promise.resolve(true)),
    pageMarksCopy: vi.fn<SavingApi["pageMarksCopy"]>(() => Promise.resolve(true)),
    compressImages: vi.fn<SavingApi["compressImages"]>(() => Promise.resolve(null)),
  } satisfies SavingApi;
  render(
    <ReaderShell
      state={{ kind: "open", document: { ...demoDocument, doc: 5, permissions } }}
      signatures={signatures}
      onOpen={vi.fn()}
      loadingDelayMs={0}
      editingApi={editing}
      savingApi={saving}
    />,
  );
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: strings.toolbar.more }));
  return { editing, saving, user, item: await screen.findByRole("menuitem", { name }) };
}

const confirm = async (user: ReturnType<typeof userEvent.setup>, button: string) => {
  const dialog = await screen.findByRole("dialog", { name: t.flattenDialog.title });
  await user.click(within(dialog).getByRole("button", { name: button }));
  await waitFor(() => expect(screen.queryByRole("dialog", { name: t.flattenDialog.title })).toBeNull());
};

describe("flattening the annotations (B12-01)", () => {
  it("asks first, and then where to save it", async () => {
    const { editing, saving, user, item } = await setup();
    await user.click(item);
    expect(editing.applyEdit).not.toHaveBeenCalled();
    await confirm(user, t.flattenDialog.confirm);
    expect(editing.applyEdit).toHaveBeenCalledExactlyOnceWith(5, { kind: "flattenAnnotations" });
    await waitFor(() => expect(saving.saveAs).toHaveBeenCalledTimes(1));
  });

  it("can be given up", async () => {
    const { editing, saving, user, item } = await setup();
    await user.click(item);
    await confirm(user, t.flattenDialog.cancel);
    expect(editing.applyEdit).not.toHaveBeenCalled();
    expect(saving.saveAs).not.toHaveBeenCalled();
  });

  it.each([
    ["invalidArgument", t.flattenNothing],
    ["signed", t.flattenSignedDocument],
    ["limitExceeded", strings.pages.saveFirst],
    ["internal", t.flattenFailed],
  ])("says why it was not done (%s), and asks for no file", async (code, message) => {
    const { editing, saving, user, item } = await setup();
    editing.applyEdit.mockRejectedValueOnce({ code, message: "" });
    await user.click(item);
    await confirm(user, t.flattenDialog.confirm);
    expect(await screen.findByText(message)).toBeInTheDocument();
    expect(saving.saveAs).not.toHaveBeenCalled();
  });

  it("is not for a signed document, and says so", async () => {
    const signature = {
      status: "valid",
      signerTrusted: false,
      reason: null,
      fieldName: "Signature1",
      signer: "Signer",
      claimedTime: null,
      certification: null,
    } as const;
    const { editing, user, item } = await setup(ALL_PERMISSIONS, {
      status: "ready",
      report: { signatures: [signature], truncated: false, hasDocMdp: false },
    });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(t.flattenSigned);
    await user.click(item);
    expect(screen.queryByRole("dialog", { name: t.flattenDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });

  it.each(["modify", "annotate"] as const)("says that the author does not allow it (%s)", async (permission) => {
    const { editing, user, item } = await setup({ ...ALL_PERMISSIONS, [permission]: false });
    expect(item).toHaveAttribute("aria-disabled", "true");
    expect(item).toHaveTextContent(strings.permissions.notAllowed);
    await user.click(item);
    expect(screen.queryByRole("dialog", { name: t.flattenDialog.title })).toBeNull();
    expect(editing.applyEdit).not.toHaveBeenCalled();
  });
});
