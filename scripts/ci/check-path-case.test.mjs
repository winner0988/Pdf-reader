import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

import { checkRepository, checkTrackedPaths, collectPaths } from "./check-path-case.mjs";

const REPO_ROOT = fileURLToPath(new URL("../..", import.meta.url));
const SCRIPT_PATH = fileURLToPath(new URL("./check-path-case.mjs", import.meta.url));

function makeTempGitRepo(t, paths) {
  const dir = mkdtempSync(join(tmpdir(), "check-path-case-"));
  t.after(() => {
    rmSync(dir, { recursive: true, force: true });
  });

  execFileSync("git", ["init", "-q"], { cwd: dir });
  // Keep exact-case entries in the index on case-insensitive filesystems so colliding paths can be tested.
  execFileSync("git", ["config", "core.ignorecase", "false"], { cwd: dir });
  const blobHash = execFileSync("git", ["hash-object", "-w", "--stdin"], {
    cwd: dir,
    input: "test\n",
    encoding: "utf8",
  }).trim();

  for (const path of paths) {
    execFileSync("git", ["update-index", "--add", "--cacheinfo", `100644,${blobHash},${path}`], {
      cwd: dir,
    });
  }
  return dir;
}

function runCli(args, cwd = REPO_ROOT) {
  return spawnSync(process.execPath, [SCRIPT_PATH, ...args], {
    cwd,
    encoding: "utf8",
  });
}

test("this repository passes", () => {
  assert.deepEqual(checkRepository(REPO_ROOT), []);
  const res = runCli(["--repo", REPO_ROOT]);
  assert.equal(res.status, 0, res.stdout + res.stderr);
  assert.match(res.stdout, /^OK: \d+ tracked files \(\d+ paths with parent folders\)/);
});

test("a normal repository with repeated identical parent folders passes", (t) => {
  const dir = makeTempGitRepo(t, [
    "Cargo.toml",
    "Cargo.lock",
    "src-tauri/Cargo.toml",
    "src-tauri/src/lib.rs",
    "src-tauri/src/main.rs",
    "src/features/shell/ReaderShell.tsx",
  ]);
  assert.deepEqual(checkRepository(dir), []);
  const res = runCli(["--repo", dir]);
  assert.equal(res.status, 0, res.stdout + res.stderr);
  assert.match(res.stdout, /^OK: 6 tracked files \(11 paths with parent folders\)/);
});

test("rejects two files that differ only in letter case", (t) => {
  const dir = makeTempGitRepo(t, ["Cargo.toml", "cargo.toml", "src-tauri/Cargo.toml", "src-tauri/cargo.toml"]);
  const problems = checkRepository(dir);
  assert.equal(problems.length, 2, JSON.stringify(problems));
  assert.match(problems[0], /^Cargo\.toml, cargo\.toml: differ only in letter case\./);
  assert.match(problems[0], /Windows checkout keeps only one/);
  assert.match(problems[0], /git's sort order and how the checkout ran/);
  assert.match(problems[1], /^src-tauri\/Cargo\.toml, src-tauri\/cargo\.toml: differ only in letter case\./);

  const res = runCli(["--repo", dir]);
  assert.equal(res.status, 1, res.stdout + res.stderr);
  assert.match(res.stdout, /::error::Cargo\.toml, cargo\.toml:/);
});

test("rejects top-level folders that differ only in letter case", (t) => {
  const dir = makeTempGitRepo(t, ["SRC-TAURI/a.txt", "src-tauri/b.txt"]);
  const problems = checkRepository(dir);
  assert.equal(problems.length, 1, JSON.stringify(problems));
  assert.match(problems[0], /^SRC-TAURI, src-tauri: differ only in letter case\./);
  assert.match(problems[0], /Windows checkout keeps only one/);

  const res = runCli([], dir);
  assert.equal(res.status, 1, res.stdout + res.stderr);
  assert.match(res.stdout, /::error::SRC-TAURI, src-tauri:/);
});

test("rejects deeper folders that differ only in letter case", (t) => {
  const dir = makeTempGitRepo(t, [
    "src/features/Shell/ReaderShell.tsx",
    "src/features/shell/Toolbar.tsx",
  ]);
  const problems = checkRepository(dir);
  assert.equal(problems.length, 1, JSON.stringify(problems));
  assert.match(problems[0], /^src\/features\/Shell, src\/features\/shell: differ only in letter case\./);
});

test("rejects Windows 8.3 short-name forms in folders and filenames", (t) => {
  const dir = makeTempGitRepo(t, [
    "SRC-TA~1/a.json",
    "SRC-TA~1/b.json",
    "src/CAPABI~1/main.json",
    "src-tauri/CARGO~1.TOM",
  ]);
  const problems = checkRepository(dir);
  assert.equal(problems.length, 3, JSON.stringify(problems));
  assert.match(problems[0], /^SRC-TA~1: has the form of a Windows short \(8\.3\) name/);
  assert.match(problems[0], /resolves to the original folder or file/);
  assert.match(problems[1], /^src-tauri\/CARGO~1\.TOM: has the form of a Windows short \(8\.3\) name/);
  assert.match(problems[2], /^src\/CAPABI~1: has the form of a Windows short \(8\.3\) name/);

  const res = runCli(["--repo", dir]);
  assert.equal(res.status, 1, res.stdout + res.stderr);
});

test("handles filenames with spaces and non-ASCII characters via git ls-files -z", (t) => {
  const dir = makeTempGitRepo(t, ["docs/my notes (測試).txt", "docs/My Notes (測試).txt"]);
  const problems = checkRepository(dir);
  assert.equal(problems.length, 1, JSON.stringify(problems));
  assert.match(
    problems[0],
    /^docs\/My Notes \(測試\)\.txt, docs\/my notes \(測試\)\.txt: differ only in letter case\./,
  );
});

test("collectPaths and checkTrackedPaths work cleanly on empty input", () => {
  assert.deepEqual([...collectPaths([])], []);
  assert.deepEqual(checkTrackedPaths([]), []);
});
