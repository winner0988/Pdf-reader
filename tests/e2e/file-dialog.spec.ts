/**
 * The helper that answers the system's file dialogs, on its own (#997): file-dialog-host.ps1 shows
 * the dialogs, so that what happens only now and then with the app happens every time.
 */
import { spawn } from "node:child_process";
import { mkdtempSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "@playwright/test";

import { answerFileDialogOf } from "./app";

type Shown = { chosen: string; boxAnswered: boolean };

let folder: string;
test.beforeEach(() => {
  // In full: the dialog gives long names, and the temporary folder may be a short one (RUNNER~1).
  folder = realpathSync.native(mkdtempSync(path.join(tmpdir(), "pdf-reader-dialog-")));
});
test.afterEach(() => {
  rmSync(folder, { recursive: true, force: true });
});

/** Shows a dialog in a process of its own while `answer` runs with that process's id. */
async function whileShown(
  mode: "Accept" | "Next" | "Stuck",
  answer: (processId: number) => Promise<unknown>,
): Promise<() => Promise<Shown>> {
  const script = path.join(import.meta.dirname, "file-dialog-host.ps1");
  const host = spawn(
    "powershell",
    ["-NoProfile", "-STA", "-ExecutionPolicy", "Bypass", "-File", script, "-Mode", mode, "-Folder", folder],
    { stdio: ["ignore", "pipe", "pipe"], windowsHide: true },
  );
  let output = "";
  host.stdout.on("data", (data: Buffer) => (output += data.toString("utf8")));
  host.stderr.on("data", (data: Buffer) => (output += data.toString("utf8")));
  const closed = new Promise<void>((resolve) => host.once("close", () => resolve()));
  try {
    await answer(host.pid!);
  } catch (error) {
    host.kill();
    await closed;
    throw error;
  }
  return async () => {
    await closed;
    return JSON.parse(output) as Shown;
  };
}

test("confirms that an existing file is replaced", async () => {
  const file = path.join(folder, "existing.txt");
  writeFileSync(file, "before");
  const shown = await whileShown("Accept", (id) => answerFileDialogOf(id, { path: file }));
  expect((await shown()).chosen).toBe(file);
});

test("leaves a dialog alone that does not belong to the file dialog", async () => {
  const file = path.join(folder, "new.txt");
  const shown = await whileShown("Next", (id) => answerFileDialogOf(id, { path: file }));
  expect(await shown()).toEqual({ chosen: file, boxAnswered: false });
});

test("says when the file dialog does not close", async () => {
  const file = path.join(folder, "new.txt");
  await expect(whileShown("Stuck", (id) => answerFileDialogOf(id, { path: file }))).rejects.toThrow(
    "the file dialog did not close",
  );
});

test("says which question kept the file dialog open", async () => {
  // A folder that does not exist: the dialog says so, and stays open.
  const file = path.join(folder, "missing", "new.txt");
  await expect(whileShown("Accept", (id) => answerFileDialogOf(id, { path: file }))).rejects.toThrow(
    /the file dialog did not close \(it showed '.+'\)/,
  );
});
