// scripts/clean-targets.sh on a throwaway repository with worktrees: it
// removes only the old target/ of a branch merged into the base, and only
// with --delete.
import { afterAll, beforeAll, expect, test } from "bun:test";
import { existsSync, mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const script = join(import.meta.dir, "clean-targets.sh");
let dir = "";
const git = (cwd: string, ...args: string[]) => {
  const out = Bun.spawnSync(["git", ...args], {
    cwd,
    env: { ...process.env, GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@example.com", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@example.com" },
  });
  if (out.exitCode !== 0) throw new Error(`git ${args.join(" ")}: ${out.stderr}`);
  return out.stdout.toString().trim();
};
// A cargo target/ whose files last changed `days` ago.
const target = (wt: string, days: number) => {
  const t = join(wt, "target");
  mkdirSync(join(t, "debug"), { recursive: true });
  writeFileSync(join(t, "CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55\n");
  writeFileSync(join(t, "debug", "bin"), "x".repeat(4096));
  const when = new Date(Date.now() - days * 86400_000);
  for (const p of [join(t, "debug", "bin"), join(t, "debug"), join(t, "CACHEDIR.TAG"), t]) utimesSync(p, when, when);
};
const run = (...args: string[]) => {
  const out = Bun.spawnSync(["bash", script, "--base", "dev", ...args], { cwd: join(dir, "repo"), env: { ...process.env, CARGO_TARGET_DIR: "" } });
  return { code: out.exitCode, stdout: out.stdout.toString(), stderr: out.stderr.toString() };
};

beforeAll(() => {
  dir = mkdtempSync(join(tmpdir(), "pyo-clean-targets-"));
  const repo = join(dir, "repo");
  mkdirSync(repo);
  git(repo, "init", "-q", "-b", "dev");
  git(repo, "commit", "-q", "--allow-empty", "-m", "first");
  // merged: a branch merged into dev. open: one with a commit dev lacks.
  // fresh: merged-looking, but built today. notcargo: no CACHEDIR.TAG.
  for (const b of ["merged", "open", "fresh", "notcargo"]) git(repo, "worktree", "add", "-q", "-b", b, join(dir, b));
  git(join(dir, "merged"), "commit", "-q", "--allow-empty", "-m", "merged work");
  git(repo, "merge", "-q", "--no-ff", "-m", "merge", "merged");
  git(join(dir, "open"), "commit", "-q", "--allow-empty", "-m", "open work");
  target(join(dir, "merged"), 10);
  target(join(dir, "open"), 10);
  target(join(dir, "fresh"), 0);
  target(join(dir, "notcargo"), 10);
  rmSync(join(dir, "notcargo", "target", "CACHEDIR.TAG"));
  target(repo, 10);
});
afterAll(() => rmSync(dir, { recursive: true, force: true }));

test("a dry run lists the merged branch's old target and removes nothing", () => {
  const out = run();
  expect(out.code).toBe(0);
  expect(out.stdout).toContain(join(dir, "merged", "target"));
  for (const wt of ["open", "fresh", "notcargo"]) expect(out.stdout).not.toContain(join(dir, wt, "target"));
  expect(out.stdout).toContain("1 to remove");
  expect(out.stdout).toContain("Kept: 1 not merged, 1 changed in the last 2 days, 1 on dev or main, 1 not cargo's.");
  expect(existsSync(join(dir, "merged", "target"))).toBe(true);
});

test("--delete removes only that target", () => {
  const out = run("--delete");
  expect(out.code).toBe(0);
  expect(out.stdout).toContain("Removed 1");
  expect(existsSync(join(dir, "merged", "target"))).toBe(false);
  expect(existsSync(join(dir, "merged", ".git"))).toBe(true);
  for (const wt of ["open", "fresh", "notcargo", "repo"]) expect(existsSync(join(dir, wt, "target"))).toBe(true);
  expect(run().stdout).toContain("Nothing to remove.");
});

test("--days 0 counts a target built today", () => {
  expect(run("--days", "0").stdout).toContain(join(dir, "fresh", "target"));
});

test("a base that isn't there stops it", () => {
  const out = Bun.spawnSync(["bash", script, "--base", "no-such-ref"], { cwd: join(dir, "repo") });
  expect(out.exitCode).toBe(1);
  expect(out.stderr.toString()).toContain("there's no no-such-ref here");
});
