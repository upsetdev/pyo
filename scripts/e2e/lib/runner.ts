// Runs tests one after another. Each gets its own machines and cleanup
// registry. Tests that ask for the shared Pyo get the same one.

import { Cleanup, firstLine } from "./cleanup";
import { missingFeature } from "./features";
import { nameFor } from "./names";
import { addSecret, hide } from "./secrets";
import type { Ctx, Machine, MachineSource, Pyo, RunInfo, StepResult, Test, TestResult } from "./types";
import { duration } from "./wait";

export class SkipError extends Error {}

export type RunnerDeps = {
  run: RunInfo;
  source: MachineSource;
  load(id: string): Promise<Test>;
  /** The shared Pyo, installed on first use. */
  sharedPyo(): Promise<Pyo>;
  /** Removes the shared Pyo's machine, once no later test needs it. */
  releasePyo?(): Promise<void>;
  /** Why the machine source can't be used here, or null. */
  sourceProblem: string | null;
  env: Record<string, string | undefined>;
  have(cmd: string): boolean;
  print(line: string): void;
};

/** Cleanup registries in use now: a signal handler runs them. */
export const active = new Set<Cleanup>();

/** Why a test can't run here, or null. Checked before it gets machines. */
export function skipReason(t: Test, d: Pick<RunnerDeps, "run" | "source" | "sourceProblem" | "env" | "have">): string | null {
  const n = t.needs ?? {};
  if (n.source && d.source.kind !== n.source) return `runs only with --machines ${n.source}`;
  if (n.publicMachines && !d.source.public) return "needs machines with public addresses (--machines hetzner)";
  const env = (n.env ?? []).filter((v) => !d.env[v]);
  if (env.length) return `set ${env.join(" and ")}`;
  const cmds = (n.commands ?? []).filter((c) => !d.have(c));
  if (cmds.length) return `needs ${cmds.join(" and ")} on this host`;
  for (const f of n.features ?? []) {
    const why = missingFeature(f, d.run.version, d.run.with);
    if (why) return why;
  }
  if ((n.machines || n.pyo) && d.sourceProblem) return d.sourceProblem;
  return null;
}

export async function runTests(ids: string[], d: RunnerDeps): Promise<(TestResult & { log: string[] })[]> {
  // Loaded first: a file that doesn't load fails as its test, and the
  // shared Pyo is released right after the last test that uses it.
  const loaded = new Map<string, Test | Error>();
  for (const id of ids) loaded.set(id, await d.load(id).catch((e) => (e instanceof Error ? e : new Error(String(e)))));
  const lastPyo = ids.findLastIndex((id) => {
    const t = loaded.get(id);
    return !(t instanceof Error) && t?.needs?.pyo;
  });
  const out: (TestResult & { log: string[] })[] = [];
  for (const [i, id] of ids.entries()) {
    const t = loaded.get(id)!;
    out.push(await runOne(id, { ...d, load: async () => (t instanceof Error ? Promise.reject(t) : t) }));
    if (i === lastPyo && d.releasePyo) await d.releasePyo();
  }
  return out;
}

async function runOne(id: string, d: RunnerDeps): Promise<TestResult & { log: string[] }> {
  const start = Date.now();
  const log: string[] = [];
  const say = (line: string) => {
    const l = hide(line);
    log.push(`${new Date().toISOString().slice(11, 19)} ${l}`);
    d.print(`   ${l}`);
  };
  const steps: StepResult[] = [];
  const cleanup = new Cleanup();
  active.add(cleanup);
  let test: Test | null = null;
  let status: TestResult["status"] = "passed";
  let note: string | undefined;
  d.print(`→ ${id}`);
  try {
    test = await d.load(id);
    const why = skipReason(test, d);
    if (why) throw new SkipError(why);
    const n = test.needs ?? {};
    const machines: Machine[] = [];
    for (let i = 0; i < (n.machines ?? 0); i++) {
      const name = nameFor(d.run.id, `${id.replace("/", "-")}-${i + 1}`);
      cleanup.add(`delete ${name}`, () => removeMachine(d, name, say));
      say(`Creating ${name} (${d.source.kind}, ${n.size ?? "medium"})`);
      machines.push(...(await d.source.create([name], n.size ?? "medium")));
    }
    let pyo: Pyo | undefined;
    if (n.pyo) {
      try {
        pyo = await d.sharedPyo();
      } catch (e) {
        throw new Error(`The shared Pyo didn't install: ${firstLine(e)}`);
      }
    }
    const ctx = makeCtx(id, d, machines, pyo, cleanup, steps, say);
    await withTimeout(test.run(ctx), test.timeoutMs ?? 30 * 60_000, id);
  } catch (e) {
    if (e instanceof SkipError) {
      status = "skipped";
      note = e.message;
    } else {
      status = "failed";
      note = firstLine(e);
      say(`Failed: ${hide(e instanceof Error ? (e.stack ?? e.message) : String(e))}`);
    }
  } finally {
    active.delete(cleanup);
    for (const f of await cleanup.run(say)) {
      steps.push({ name: "cleanup", status: "failed", ms: 0, note: f });
      if (status !== "failed") {
        status = "failed";
        note = `Cleanup failed: ${f}`;
      }
    }
  }
  const ms = Date.now() - start;
  d.print(`${status === "passed" ? "✅" : status === "failed" ? "❌" : "⏭️"} ${id} ${duration(ms)}${note ? `: ${hide(note)}` : ""}`);
  return { id, name: test?.name ?? id, status, ms, note: note && hide(note), steps, log };
}

async function removeMachine(d: RunnerDeps, name: string, say: (l: string) => void) {
  if (d.run.keep) {
    say(`Kept ${name} (--keep). Remove it with: bun scripts/e2e/run.ts sweep --machines ${d.source.kind} --run ${d.run.id}`);
    return;
  }
  // Also when creating it failed halfway: it may exist anyway.
  if ((await d.source.list()).includes(name)) await d.source.remove(name);
}

function makeCtx(id: string, d: RunnerDeps, machines: Machine[], pyo: Pyo | undefined, cleanup: Cleanup, steps: StepResult[], say: (l: string) => void): Ctx {
  const has = (f: string) => missingFeature(f, pyo?.version ?? d.run.version, d.run.with) === null;
  return {
    id,
    run: d.run,
    machines,
    source: d.source,
    get pyo(): Pyo {
      if (!pyo) throw new Error("This test didn't ask for the shared Pyo (needs: { pyo: true }).");
      return pyo;
    },
    name: (part) => nameFor(d.run.id, part),
    cleanup: (label, fn) => cleanup.add(label, fn),
    async step(name, fn, opts = {}) {
      const why = opts.skipIf || (opts.feature ? missingFeature(opts.feature, pyo?.version ?? d.run.version, d.run.with) : null);
      if (why) {
        steps.push({ name, status: "skipped", ms: 0, note: why });
        say(`⏭️ ${name}: ${why}`);
        return undefined;
      }
      const t = Date.now();
      try {
        const v = await fn();
        steps.push({ name, status: "passed", ms: Date.now() - t });
        say(`✓ ${name} (${duration(Date.now() - t)})`);
        return v;
      } catch (e) {
        const skipped = e instanceof SkipError;
        steps.push({ name, status: skipped ? "skipped" : "failed", ms: Date.now() - t, note: hide(firstLine(e)) });
        say(`${skipped ? "⏭️" : "✗"} ${name}`);
        throw e;
      }
    },
    skip(reason): never {
      throw new SkipError(reason);
    },
    log: say,
    has,
    env(name, opts = {}) {
      const v = d.env[name] || undefined;
      if (opts.secret) addSecret(v);
      return v;
    },
  };
}

async function withTimeout<T>(p: Promise<T>, ms: number, what: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const limit = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error(`${what} took longer than ${duration(ms)} and was stopped.`)), ms);
  });
  try {
    return await Promise.race([p, limit]);
  } finally {
    clearTimeout(timer);
  }
}
