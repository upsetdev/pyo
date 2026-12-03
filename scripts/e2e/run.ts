#!/usr/bin/env bun
// pyo-e2e: Pyo's end-to-end tests on throwaway machines (docs/e2e.md).
//
//   bun scripts/e2e/run.ts smoke --version 0.52.0
//   bun scripts/e2e/run.ts deploy network/tls --version 0.52.0 --machines hetzner --report out/
//   bun scripts/e2e/run.ts list
//   bun scripts/e2e/run.ts sweep [--machines multipass] [--run ID] [--dry-run]

import { chmodSync, mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { sourceFor, sweep, sweepable, SOURCES } from "./machines";
import { Cleanup, firstLine } from "./lib/cleanup";
import { have } from "./lib/exec";
import { FEATURES } from "./lib/features";
import { installPyo } from "./lib/install";
import { nameFor, runId } from "./lib/names";
import { isReleaseVersion } from "./lib/release";
import { type RunMeta, summary, table, writeReport } from "./lib/report";
import { active, runTests } from "./lib/runner";
import { listTests, select } from "./lib/select";
import { notify } from "./lib/telegram";
import type { Pyo, Test } from "./lib/types";
import { SUITES } from "./suites";

const HERE = import.meta.dir;
const TESTS = join(HERE, "tests");
const REPO = resolve(HERE, "../..");

export type Args = {
  command: "run" | "list" | "sweep";
  selection: string[];
  version?: string;
  machines: string;
  keep: boolean;
  report?: string;
  with: string[];
  run?: string;
  dryRun: boolean;
};

export function parseArgs(argv: string[]): Args {
  const a: Args = { command: "run", selection: [], machines: "multipass", keep: false, with: [], dryRun: false };
  if (argv[0] === "list" || argv[0] === "sweep") a.command = argv.shift() as Args["command"];
  const value = (flag: string) => {
    const v = argv.shift();
    if (!v || v.startsWith("--")) throw new Error(`${flag} takes a value.`);
    return v;
  };
  while (argv.length) {
    const arg = argv.shift()!;
    switch (arg) {
      case "--version":
        a.version = value(arg).replace(/^v/, "");
        break;
      case "--machines":
        a.machines = value(arg);
        break;
      case "--keep":
        a.keep = true;
        break;
      case "--report":
        a.report = value(arg);
        break;
      case "--with":
        a.with.push(value(arg));
        break;
      case "--run":
        a.run = value(arg);
        break;
      case "--dry-run":
        a.dryRun = true;
        break;
      case "-h":
      case "--help":
        throw new Error(usage());
      default:
        if (arg.startsWith("-")) throw new Error(`Unknown option ${arg}.\n\n${usage()}`);
        a.selection.push(arg);
    }
  }
  if (!(SOURCES as readonly string[]).includes(a.machines)) throw new Error(`--machines takes ${SOURCES.join(", ")}.`);
  for (const f of a.with) if (!FEATURES[f]) throw new Error(`--with ${f}: there's no such feature. Features: ${Object.keys(FEATURES).join(", ")}.`);
  if (a.command === "run") {
    if (!a.version) throw new Error(`Set --version to the Pyo release to test, like --version 0.52.0.\n\n${usage()}`);
    if (!isReleaseVersion(a.version)) throw new Error(`--version ${a.version}: give a release like 0.52.0. install.sh takes no release candidates.`);
  }
  if (a.run !== undefined && !/^[a-z0-9]{6}$/.test(a.run)) throw new Error("--run takes a run id: 6 lowercase letters and digits.");
  return a;
}

function usage(): string {
  return `Usage:
  bun scripts/e2e/run.ts <suite|folder|test...> --version X.Y.Z [--machines ${SOURCES.join("|")}] [--keep] [--report DIR] [--with FEATURE]
  bun scripts/e2e/run.ts list
  bun scripts/e2e/run.ts sweep [--machines ${SOURCES.join("|")}] [--run ID] [--dry-run]

Suites: ${Object.keys(SUITES).join(", ")}. Docs: docs/e2e.md`;
}

async function load(id: string): Promise<Test> {
  const mod = await import(join(TESTS, `${id}.ts`));
  if (!mod.default?.run) throw new Error(`${id}.ts has no default export with run(ctx).`);
  return mod.default as Test;
}

async function list() {
  console.log("Suites:");
  for (const [name, items] of Object.entries(SUITES)) console.log(`  ${name}: ${items.join(", ")}`);
  console.log("\nTests:");
  for (const id of listTests(TESTS)) {
    const t = await load(id);
    const n = t.needs ?? {};
    const needs = [
      n.pyo && "shared Pyo",
      n.machines && `${n.machines} machine${n.machines > 1 ? "s" : ""}`,
      n.publicMachines && "public machines",
      n.source && `--machines ${n.source}`,
      ...(n.env ?? []),
      ...(n.commands ?? []),
    ].filter(Boolean);
    console.log(`  ${id.padEnd(28)} ${t.name}${needs.length ? ` (needs ${needs.join(", ")})` : ""}`);
  }
}

async function sweepCommand(a: Args) {
  const tmp = mkdtempSync(join(tmpdir(), "pyoe2e-sweep-"));
  try {
    const source = sourceFor(a.machines, runId(), tmp);
    const why = await source.unavailable();
    if (why) throw new Error(`Can't sweep ${a.machines}: ${why}.`);
    if (a.dryRun) {
      const names = sweepable(await source.list(), a.run);
      console.log(names.length ? `Would remove:\n${names.map((n) => `  ${n}`).join("\n")}` : "Nothing to remove.");
      return 0;
    }
    const { removed, failed } = await sweep(source, a.run, (l) => console.log(l));
    console.log(removed.length ? `Removed ${removed.length}.` : "Nothing to remove.");
    for (const f of failed) console.error(`Couldn't remove ${f}`);
    return failed.length ? 1 : 0;
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

async function runCommand(a: Args): Promise<number> {
  const ids = select(a.selection, listTests(TESTS), SUITES);
  const id = runId();
  const tmp = mkdtempSync(join(tmpdir(), `pyoe2e-${id}-`));
  chmodSync(tmp, 0o700);
  const run = { id, version: a.version!, repo: REPO, keep: a.keep, with: a.with, tmp };
  const source = sourceFor(a.machines, id, tmp);
  const sourceProblem = await source.unavailable();
  const print = (l: string) => console.log(l);
  const startedAt = new Date().toISOString();
  print(`pyo-e2e run ${id}: Pyo ${run.version} on ${a.machines}, ${ids.length} test${ids.length === 1 ? "" : "s"}`);

  // The shared Pyo: one machine, installed when a test first asks.
  const fixture = new Cleanup();
  let shared: Promise<Pyo> | null = null;
  const sharedPyo = () =>
    (shared ??= (async () => {
      const name = nameFor(id, "pyo");
      fixture.add(`delete ${name}`, async () => {
        if (a.keep) return print(`Kept ${name} (--keep).`);
        if ((await source.list()).includes(name)) await source.remove(name);
      });
      print(`   Creating ${name} for the shared Pyo`);
      const [m] = await source.create([name], "medium");
      print(`   Installing Pyo ${run.version} on ${name}`);
      return installPyo(m, run.version, { run: id, tmp, log: (l) => print(`   ${l}`) });
    })());
  const releasePyo = async () => {
    for (const f of await fixture.run((l) => print(`   ${l}`))) print(`⚠️ ${f}`);
  };
  const finish = async () => {
    for (const c of [...active].reverse()) await c.run((l) => print(`   ${l}`));
    await releasePyo();
    if (!a.keep) await source.close?.().catch((e) => print(`⚠️ ${firstLine(e)}`));
    if (a.keep) print(`Kept this run's files in ${tmp} (the SSH key of Hetzner machines is there).`);
    else rmSync(tmp, { recursive: true, force: true });
  };
  for (const [sig, code] of [["SIGINT", 130], ["SIGTERM", 143]] as const) {
    process.once(sig, () => {
      print(`\nStopped (${sig}). Cleaning up.`);
      finish().finally(() => process.exit(code));
    });
  }

  const results = await runTests(ids, { run, source, load, sharedPyo, releasePyo, sourceProblem, env: process.env, have, print });
  await finish();

  const meta: RunMeta = { run: id, version: run.version, machines: a.machines, selection: a.selection, startedAt, finishedAt: new Date().toISOString() };
  print(`\n${table(results)}`);
  if (results.every((r) => r.status === "skipped")) print("⚠️ Every test was skipped. Nothing was checked.");
  if (a.report) {
    writeReport(a.report, meta, results);
    print(`Report: ${join(a.report, "report.md")}`);
  }
  const sent = await notify(summary(meta, results));
  if (sent) print(sent);
  return results.some((r) => r.status === "failed") ? 1 : 0;
}

if (import.meta.main) {
  try {
    const a = parseArgs(process.argv.slice(2));
    const code = a.command === "list" ? (await list(), 0) : a.command === "sweep" ? await sweepCommand(a) : await runCommand(a);
    process.exit(code);
  } catch (e) {
    console.error(e instanceof Error ? e.message : String(e));
    process.exit(2);
  }
}
