// The machine sources, and sweep: removing what crashed runs left.

import { isOurs } from "../lib/names";
import type { MachineSource } from "../lib/types";
import { hetzner } from "./hetzner";
import { multipass } from "./multipass";
import { sandbox } from "./sandbox";

export const SOURCES = ["multipass", "hetzner", "sandbox"] as const;

export function sourceFor(kind: string, run: string, tmp: string): MachineSource {
  switch (kind) {
    case "multipass":
      return multipass();
    case "hetzner":
      return hetzner(run, tmp);
    case "sandbox":
      return sandbox();
    default:
      throw new Error(`There's no machine source "${kind}". Pick one of: ${SOURCES.join(", ")}.`);
  }
}

/** The names sweep removes: ours (names.ts), of one run when `run` is given. */
export function sweepable(names: string[], run?: string): string[] {
  return names.filter((n) => isOurs(n, run));
}

/** Removes every machine with the run prefix. Returns what went and what couldn't. */
export async function sweep(source: MachineSource, run?: string, log: (l: string) => void = () => {}) {
  const removed: string[] = [];
  const failed: string[] = [];
  for (const name of sweepable(await source.list(), run)) {
    try {
      log(`Removing ${name}`);
      await source.remove(name);
      removed.push(name);
    } catch (e) {
      failed.push(`${name}: ${e instanceof Error ? e.message : String(e)}`);
    }
  }
  return { removed, failed };
}
