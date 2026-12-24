import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";

import { LinkEditDialog } from "@/features/links/LinkEditDialog";
import {
  validateLinkPage,
  validateLinkUri,
} from "@/features/links/validation";
import { strings } from "@/i18n";
import { LIMITS } from "@/ipc/generated/contract";

const t = strings.links;

function deferred<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe("LinkEditDialog validation helpers", () => {
  it("validates page numbers within document range", () => {
    expect(validateLinkPage("1", 5)).toBeNull();
    expect(validateLinkPage("5", 5)).toBeNull();
    expect(validateLinkPage("0", 5)).toBe(t.pageNumberError(5));
    expect(validateLinkPage("6", 5)).toBe(t.pageNumberError(5));
    expect(validateLinkPage("abc", 5)).toBe(t.pageNumberError(5));
    expect(validateLinkPage(" 2 ", 5)).toBe(t.pageNumberError(5));
  });

  it("validates link URIs against main-process rules", () => {
    // Accepted URIs
    expect(validateLinkUri("https://example.com")).toBeNull();
    expect(validateLinkUri("http://example.com/path?q=1#x")).toBeNull();
    expect(validateLinkUri("mailto:user@example.com")).toBeNull();
    expect(validateLinkUri("HTTPS://EXAMPLE.COM")).toBeNull();
    expect(validateLinkUri("  https://example.com  ")).toBeNull();

    // Empty and whitespace
    expect(validateLinkUri("")).toBe(t.uriError);
    expect(validateLinkUri("   ")).toBe(t.uriError);
    expect(validateLinkUri("https://example.com/with space")).toBe(t.uriError);
    expect(validateLinkUri("https://example.com/a\tb")).toBe(t.uriError);
    expect(validateLinkUri("https://example.com/a\nb")).toBe(t.uriError);

    // Disallowed schemes and missing //
    expect(validateLinkUri("ftp://example.com")).toBe(t.uriError);
    expect(validateLinkUri("javascript:alert(1)")).toBe(t.uriError);
    expect(validateLinkUri("file:///c:/path")).toBe(t.uriError);
    expect(validateLinkUri("example.com")).toBe(t.uriError);
    expect(validateLinkUri("http:example.com")).toBe(t.uriError);
    expect(validateLinkUri("https:example.com")).toBe(t.uriError);

    // Empty host for http/https
    expect(validateLinkUri("https://")).toBe(t.uriEmptyHost);
    expect(validateLinkUri("http://")).toBe(t.uriEmptyHost);
    expect(validateLinkUri("https:///")).toBe(t.uriEmptyHost);
    expect(validateLinkUri("https:///x")).toBe(t.uriEmptyHost);
    expect(validateLinkUri("https://?x")).toBe(t.uriEmptyHost);
    expect(validateLinkUri("https://#x")).toBe(t.uriEmptyHost);

    // Empty recipient for mailto
    expect(validateLinkUri("mailto:")).toBe(t.uriEmptyRecipient);
    expect(validateLinkUri("MAILTO:")).toBe(t.uriEmptyRecipient);

    // Control characters and every invisible format character range (head and tail)
    for (const hidden of [
      "\u0000",
      "\u001f",
      "\u007f",
      "\u009f",
      "\u061c",
      "\u200b",
      "\u200f",
      "\u202a",
      "\u202e",
      "\u2060",
      "\u2069",
      "\ufeff",
    ]) {
      expect(validateLinkUri(`https://example.com/${hidden}`)).toBe(t.uriHiddenChars);
    }
    expect(validateLinkUri("\ufeffhttps://example.com")).toBe(t.uriHiddenChars);

    // UTF-8 byte length limit (measured in bytes, not UTF-16 code units)
    const prefix = "https://example.com/";
    const maxAscii = prefix + "a".repeat(LIMITS.maxUriBytes - prefix.length);
    expect(validateLinkUri(maxAscii)).toBeNull();
    expect(validateLinkUri(`${maxAscii}a`)).toBe(t.uriTooLong);

    const cjkChars = Math.floor((LIMITS.maxUriBytes - prefix.length) / 3);
    const maxCjk = prefix + "字".repeat(cjkChars);
    expect(maxCjk.length).toBeLessThan(LIMITS.maxUriBytes);
    expect(validateLinkUri(maxCjk)).toBeNull();
    expect(validateLinkUri(`${maxCjk}a`)).toBe(t.uriTooLong);
  });
});

describe("LinkEditDialog component", () => {
  it("renders in add mode and submits page target", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onCancel = vi.fn();

    render(
      <LinkEditDialog
        mode="add"
        pageCount={10}
        onConfirm={onConfirm}
        onCancel={onCancel}
      />
    );

    expect(screen.getByText(t.addTitle)).toBeInTheDocument();
    const input = screen.getByLabelText(t.pageNumber);
    await user.clear(input);
    await user.type(input, "3");
    await user.click(screen.getByRole("button", { name: t.add }));

    expect(onConfirm).toHaveBeenCalledWith({ kind: "page", page: 2 });
  });

  it("switches to URI tab and submits web address", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onCancel = vi.fn();

    render(
      <LinkEditDialog
        mode="add"
        pageCount={10}
        onConfirm={onConfirm}
        onCancel={onCancel}
      />
    );

    await user.click(screen.getByRole("tab", { name: t.targetUri }));
    const input = screen.getByLabelText(t.uriLabel);
    await user.clear(input);
    await user.type(input, "https://example.org/docs");
    await user.click(screen.getByRole("button", { name: t.add }));

    expect(onConfirm).toHaveBeenCalledWith({
      kind: "uri",
      uri: "https://example.org/docs",
    });
  });

  it("renders delete button in edit mode and triggers callback", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onDelete = vi.fn();
    const onCancel = vi.fn();

    render(
      <LinkEditDialog
        mode="edit"
        pageCount={10}
        initialTarget={{ kind: "uri", uri: "https://initial.example/" }}
        onConfirm={onConfirm}
        onDelete={onDelete}
        onCancel={onCancel}
      />
    );

    expect(screen.getByText(t.editTitle)).toBeInTheDocument();
    const deleteBtn = screen.getByRole("button", { name: t.delete });
    await user.click(deleteBtn);
    expect(onDelete).toHaveBeenCalled();
  });

  it("rejects the default https:// prefix without calling onConfirm", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();

    render(
      <LinkEditDialog
        mode="add"
        pageCount={10}
        onConfirm={onConfirm}
        onCancel={vi.fn()}
      />
    );

    await user.click(screen.getByRole("tab", { name: t.targetUri }));
    await user.click(screen.getByRole("button", { name: t.add }));

    expect(screen.getByRole("alert")).toHaveTextContent(t.uriEmptyHost);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it("disables submit and delete while pending, blocks synchronous double submit, and clears failure on edit", async () => {
    const user = userEvent.setup();
    const pending = deferred<void>();
    const onConfirm = vi.fn().mockReturnValueOnce(pending.promise);
    const onDelete = vi.fn();
    const onCancel = vi.fn();

    render(
      <LinkEditDialog
        mode="edit"
        pageCount={10}
        initialTarget={{ kind: "uri", uri: "https://initial.example/" }}
        onConfirm={onConfirm}
        onDelete={onDelete}
        onCancel={onCancel}
      />
    );

    const dialog = screen.getByRole("dialog");
    const form = dialog.querySelector("form")!;
    // Two synchronous submits before React re-renders only trigger one onConfirm call.
    fireEvent.submit(form);
    fireEvent.submit(form);
    expect(onConfirm).toHaveBeenCalledTimes(1);

    await waitFor(() => {
      expect(within(dialog).getByRole("button", { name: t.save })).toBeDisabled();
      expect(within(dialog).getByRole("button", { name: t.delete })).toBeDisabled();
      expect(within(dialog).getByRole("button", { name: t.cancel })).toBeEnabled();
    });

    pending.reject(new Error("rejected"));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.editFailed);
    expect(within(dialog).getByLabelText(t.uriLabel)).toHaveValue("https://initial.example/");
    expect(within(dialog).getByRole("button", { name: t.save })).toBeEnabled();
    expect(within(dialog).getByRole("button", { name: t.delete })).toBeEnabled();

    // Changing input clears the error.
    await user.type(within(dialog).getByLabelText(t.uriLabel), "next");
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();

    // Switching tabs also clears a failure alert.
    onConfirm.mockRejectedValueOnce(new Error("rejected again"));
    await user.click(within(dialog).getByRole("button", { name: t.save }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent(t.editFailed);
    await user.click(within(dialog).getByRole("tab", { name: t.targetPage }));
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
  });
});
