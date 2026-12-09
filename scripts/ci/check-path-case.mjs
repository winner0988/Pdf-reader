#!/usr/bin/env node
// Fails if tracked paths in git (files or their parent folders) differ only in letter case, or
// have any segment in the form of a Windows 8.3 short name (~ followed by digits) (#700).
// On Windows, a checkout keeps only one of the colliding paths (which one depends on git's sort
// order and how the checkout ran), and a short name resolves to the original folder or file.
//
// Usage: node scripts/ci/check-path-case.mjs [--repo <dir>]
// Tests: node --test scripts/ci/*.test.mjs

import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const SHORT_NAME_PATTERN = /~\d/;

const compareCodePoints = (a, b) => (a < b ? -1 : a > b ? 1 : 0);

/** Lists every tracked path in `repoRoot` from git's index using NUL-delimited output. */
export function listTrackedFiles(repoRoot) {
  const output = execFileSync("git", ["-C", repoRoot, "ls-files", "-z"], {
    encoding: "utf8",
    maxBuffer: 1 << 30,
  });
  return output.split("\0").filter((entry) => entry.length > 0);
}

/** Collects every tracked path and each of its parent folders into a deduplicated Set. */
export function collectPaths(trackedFiles) {
  const paths = new Set();
  for (const filePath of trackedFiles) {
    const parts = filePath.split("/");
    for (let i = 1; i <= parts.length; i++) {
      paths.add(parts.slice(0, i).join("/"));
    }
  }
  return paths;
}

/** Checks a deduplicated Set of paths (files and parent folders) for case collisions and 8.3 names. */
export function checkCollectedPaths(paths) {
  const problems = [];
  const byLower = new Map();

  for (const path of paths) {
    const lower = path.toLowerCase();
    let group = byLower.get(lower);
    if (!group) {
      group = [];
      byLower.set(lower, group);
    }
    group.push(path);
  }

  for (const lower of [...byLower.keys()].sort(compareCodePoints)) {
    const group = byLower.get(lower);
    if (group.length > 1) {
      group.sort(compareCodePoints);
      problems.push(
        `${group.join(", ")}: differ only in letter case. A Windows checkout keeps only one of them ` +
          "(which one depends on git's sort order and how the checkout ran). Rename or delete the duplicate (#700).",
      );
    }
  }

  for (const path of [...paths].sort(compareCodePoints)) {
    const slash = path.lastIndexOf("/");
    const segment = slash === -1 ? path : path.slice(slash + 1);
    if (SHORT_NAME_PATTERN.test(segment)) {
      problems.push(
        `${path}: has the form of a Windows short (8.3) name (~ followed by digits), which Windows ` +
          "resolves to the original folder or file it belongs to (for example, SRC-TA~1 can resolve to " +
          "src-tauri). Rename or delete it (#700).",
      );
    }
  }

  return problems;
}

/** Checks an explicit list of tracked file paths (plus their parent folders). */
export function checkTrackedPaths(trackedFiles) {
  return checkCollectedPaths(collectPaths(trackedFiles));
}

/** Checks every tracked file and parent folder in the git repository at `repoRoot`. */
export function checkRepository(repoRoot) {
  return checkTrackedPaths(listTrackedFiles(repoRoot));
}

function parseArgs(argv) {
  let repoRoot = process.cwd();
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === "--repo") {
      if (!argv[i + 1]) {
        return { error: "missing directory after --repo; usage: node scripts/ci/check-path-case.mjs [--repo <dir>]" };
      }
      repoRoot = resolve(argv[++i]);
    } else {
      return { error: `unknown argument ${argv[i]}; usage: node scripts/ci/check-path-case.mjs [--repo <dir>]` };
    }
  }
  return { repoRoot };
}

function main(argv) {
  const parsed = parseArgs(argv);
  if (parsed.error) {
    console.log(`::error::${parsed.error}`);
    return 2;
  }

  const trackedFiles = listTrackedFiles(parsed.repoRoot);
  const paths = collectPaths(trackedFiles);
  const problems = checkCollectedPaths(paths);

  if (problems.length > 0) {
    for (const problem of problems) {
      console.log(`::error::${problem}`);
    }
    return 1;
  }

  console.log(
    `OK: ${trackedFiles.length} tracked files (${paths.size} paths with parent folders) have no case collisions or Windows short (8.3) names.`,
  );
  return 0;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
