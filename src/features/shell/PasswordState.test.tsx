import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";

import { PasswordState } from "@/features/shell/states";
import { strings } from "@/i18n";

const t = strings.password;

it("clears the password when the user cancels, even if the tab is still there (#908)", async () => {
  const onCancel = vi.fn();
  render(<PasswordState displayName="form.pdf" wrong={false} onUnlock={vi.fn()} onCancel={onCancel} />);
  const user = userEvent.setup();
  await user.type(screen.getByLabelText(t.label), "secret");
  await user.click(screen.getByRole("button", { name: t.cancel }));
  expect(onCancel).toHaveBeenCalledOnce();
  expect(screen.getByLabelText(t.label)).toHaveValue("");
  expect(screen.queryByText(t.valuesWaiting)).not.toBeInTheDocument();
});
