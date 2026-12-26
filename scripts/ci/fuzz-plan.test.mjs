import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(here, "../..");

// On Windows, "bash" may be WSL's, so take the one that comes with Git.
function findBash() {
  if (process.platform !== "win32") return "bash";
  const execPath = execFileSync("git", ["--exec-path"], { encoding: "utf8" }).trim();
  const gitBash = join(execPath, "../../../bin/bash.exe");
  return existsSync(gitBash) ? gitBash : "bash";
}
const bash = findBash();

const ALL = ["open_document", "ocr", "edit_document"];

function plan(event, inputs = {}, targets = ALL.join("\n")) {
  const env = { ...process.env, GITHUB_EVENT_NAME: event, FUZZ_TARGETS: targets };
  delete env.INPUT_SECONDS;
  delete env.INPUT_TARGET;
  const { status, stdout, stderr } = spawnSync(bash, ["scripts/ci/fuzz-plan.sh"], {
    cwd: repoRoot,
    env: { ...env, ...inputs },
    encoding: "utf8",
  });
  return { status, stdout, stderr };
}

function accepted(result, targets, seconds) {
  assert.deepEqual(result, {
    status: 0,
    stdout: `targets=${JSON.stringify(targets)}\nseconds=${seconds}\n`,
    stderr: "",
  });
}

function rejected(result, message, label) {
  assert.equal(result.status, 1, label);
  assert.equal(result.stdout, "", label);
  // One line only: nothing of the input is printed back.
  assert.match(result.stderr, /^::error::[^\n]*\n$/, label);
  assert.match(result.stderr, message, label);
}

test("pull requests and the schedule keep their times and run every target", () => {
  accepted(plan("pull_request"), ALL, 120);
  accepted(plan("schedule"), ALL, 1200);
  // Inputs only count for a manual run.
  accepted(plan("pull_request", { INPUT_SECONDS: "3600", INPUT_TARGET: "ocr" }), ALL, 120);
  accepted(plan("schedule", { INPUT_SECONDS: "", INPUT_TARGET: "" }), ALL, 1200);
});

test("a manual run takes the seconds and one target", () => {
  accepted(plan("workflow_dispatch", { INPUT_SECONDS: "1200", INPUT_TARGET: "" }), ALL, 1200);
  for (const target of ALL) {
    accepted(plan("workflow_dispatch", { INPUT_SECONDS: "1800", INPUT_TARGET: target }), [target], 1800);
  }
  for (const seconds of ["60", "99", "100", "3600"]) {
    accepted(plan("workflow_dispatch", { INPUT_SECONDS: seconds }), ALL, seconds);
  }
});

test("seconds that are not a plain integer in range are rejected", () => {
  for (const seconds of [
    "", "0", "1", "59", "3601", "9999", "10000", "-1800", "+1800", "1800.0", "1e3", "0x708",
    "01800", "0100", "00", " 1800", "1800 ", "18 00", "1800\n", "\n1800", "1800\n::error::x",
    "1800\nseconds=9", "9".repeat(400), "18446744073709553416", "１８００", "abc", "seconds",
    "$(id)", "`id`", "1800;id", "a[$(id)]", "*",
  ]) {
    const result = plan("workflow_dispatch", { INPUT_SECONDS: seconds });
    rejected(result, /seconds must be a whole number from 60 to 3600/, JSON.stringify(seconds));
  }
  rejected(plan("workflow_dispatch"), /seconds must be/, "not set");
});

test("a target that is not exactly a known one is rejected", () => {
  for (const target of [
    "nope", "OCR", "oc", "ocr2", " ocr", "ocr ", " ", "\n", "ocr\n", "ocr\nedit_document",
    "ocr edit_document", "ocr,edit_document", "*", "o?r", "[a-z]*", ".*", "../ocr", "$(id)", '"ocr"',
    "-n",
  ]) {
    const result = plan("workflow_dispatch", { INPUT_SECONDS: "1800", INPUT_TARGET: target });
    rejected(result, /target must be empty or exactly one of: open_document ocr edit_document$/m, JSON.stringify(target));
  }
});

test("an unknown event or a bad target list is an error", () => {
  rejected(plan("push"), /no plan for this event/, "push");
  rejected(plan("schedule", {}, " \n "), /FUZZ_TARGETS is empty/, "empty list");
  rejected(plan("schedule", {}, 'ocr "x"'), /not a fuzz target's/, "quotes in the list");
});

test("the workflow lists every target in fuzz/fuzz_targets once, and nothing else", () => {
  const workflow = readFileSync(join(repoRoot, ".github/workflows/fuzz.yml"), "utf8");
  const block = workflow.match(/^( *)FUZZ_TARGETS: >-\n((?:\1 +\S+\n)+)/m);
  assert.ok(block, "fuzz.yml has a FUZZ_TARGETS list with one name per line");
  const files = readdirSync(join(repoRoot, "fuzz/fuzz_targets"))
    .filter((name) => name.endsWith(".rs"))
    .map((name) => name.slice(0, -3));
  assert.deepEqual(block[2].trim().split(/\s+/).sort(), files.sort());
});
