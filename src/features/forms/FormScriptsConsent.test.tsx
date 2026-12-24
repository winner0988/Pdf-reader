import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, useSyncExternalStore } from "react";
import { describe, expect, it, vi } from "vitest";

import { FormScripts, type FormScriptAvailability, type FormScriptOutcome } from "@/features/forms/formScripts";
import { FormScriptsBanner } from "@/features/forms/FormScriptsBanner";
import { FormScriptsDialog } from "@/features/forms/FormScriptsDialog";
import { SecurityBanner } from "@/features/security-banner/SecurityBanner";
import { strings } from "@/i18n";

const t = strings.forms.scripts;

/** The pieces together, around one box that asks as a field with scripts does. */
function Form({ scripts }: { scripts: FormScripts }) {
  const state = useSyncExternalStore(scripts.subscribe, scripts.getState);
  const [value, setValue] = useState("");
  return (
    <>
      <SecurityBanner
        findings={[{ kind: "javaScript", count: 1 }]}
        scanComplete
        formScripts={state}
        detailsOpen={false}
        detailsId="details"
        onToggleDetails={() => {}}
        onDismiss={() => {}}
      />
      {state.notice && <FormScriptsBanner notice={state.notice} onDismiss={() => scripts.dismissNotice()} />}
      <input
        aria-label="Amount"
        value={value}
        onChange={(event) => {
          setValue(event.target.value);
          void scripts.whenAnswered(5);
        }}
      />
      <FormScriptsDialog open={state.consent === "asking"} onAnswer={(run) => scripts.answer(run)} />
    </>
  );
}

function setup(availability: FormScriptAvailability = "available") {
  const api = { enable: vi.fn((): Promise<FormScriptOutcome> => Promise.resolve({ kind: "done", blocked: [] })) };
  const scripts = new FormScripts(api);
  scripts.setAvailability(availability);
  render(<Form scripts={scripts} />);
  return { api, scripts, user: userEvent.setup(), box: () => screen.getByRole("textbox", { name: "Amount" }) };
}

describe("asking before a form's scripts run (#908, ADR 0021)", () => {
  it("asks at the first change, with 不要 as the default", async () => {
    const { api, box, user } = setup();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getByText(strings.banner.formScriptsNotRun)).toBeInTheDocument();
    await user.type(box(), "1");
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveAccessibleDescription(
      "這份表單有自動計算的腳本。要在沙盒中執行嗎？它只能讀寫這份表單的欄位。",
    );
    await waitFor(() => expect(screen.getByRole("button", { name: "不要" })).toHaveFocus());
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("runs the scripts after 執行, and gives the box back", async () => {
    const { api, box, user } = setup();
    await user.type(box(), "1");
    await user.click(await screen.findByRole("button", { name: t.run }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(api.enable).toHaveBeenCalledExactlyOnceWith(5);
    await waitFor(() => expect(box()).toHaveFocus());
    await user.keyboard("2");
    expect(box()).toHaveValue("12");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    // The banner no longer says that no script runs.
    expect(screen.getByText(/除了你同意在沙盒中執行的表單腳本/)).toBeInTheDocument();
    expect(screen.queryByText(strings.banner.formScriptsNotRun)).not.toBeInTheDocument();
  });

  it.each([
    ["不要", (user: ReturnType<typeof userEvent.setup>) => user.click(screen.getByRole("button", { name: "不要" }))],
    ["Enter on the default button", (user: ReturnType<typeof userEvent.setup>) => user.keyboard("{Enter}")],
    ["Escape", (user: ReturnType<typeof userEvent.setup>) => user.keyboard("{Escape}")],
  ])("does not run them after %s, and does not ask again", async (_name, decline) => {
    const { api, box, user, scripts } = setup();
    await user.type(box(), "1");
    await screen.findByRole("dialog");
    await waitFor(() => expect(screen.getByRole("button", { name: "不要" })).toHaveFocus());
    await decline(user);
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    await user.type(box(), "2");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(scripts.getState().consent).toBe("declined");
    expect(api.enable).not.toHaveBeenCalled();
  });

  it("does not ask when the scripts are over 1 MB, and says why", async () => {
    const { box, user } = setup("tooLarge");
    expect(screen.getByRole("alert")).toHaveTextContent(t.notices.tooLarge);
    await user.type(box(), "1");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("says that scripts which ran too long were stopped, until the notice is closed", async () => {
    const { api, box, user } = setup();
    api.enable.mockResolvedValue({ kind: "timedOut" });
    await user.type(box(), "1");
    await user.click(await screen.findByRole("button", { name: t.run }));
    expect(await screen.findByText("表單的腳本執行太久，已停止")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: t.dismiss }));
    expect(screen.queryByText("表單的腳本執行太久，已停止")).not.toBeInTheDocument();
  });

  it("names what a script tried to do in the banner of blocked content", async () => {
    const { api, box, user } = setup();
    api.enable.mockResolvedValue({ kind: "done", blocked: ["alert", "launchUrl"] });
    await user.type(box(), "1");
    await user.click(await screen.findByRole("button", { name: t.run }));
    const said = await screen.findByText("表單的腳本想要顯示訊息、開啟網址，已封鎖。");
    expect(screen.getByRole("region", { name: strings.banner.label })).toContainElement(said);
  });
});
