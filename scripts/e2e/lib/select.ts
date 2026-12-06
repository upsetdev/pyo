// Which tests a command line means: suites, folders and tests, in the
// order given, each test once.

import { readdirSync } from "node:fs";
import { join, relative } from "node:path";

/** Every test id under `dir` ("deploy/image" for tests/deploy/image.ts), sorted. */
export function listTests(dir: string): string[] {
  const out: string[] = [];
  const walk = (d: string) => {
    for (const e of readdirSync(d, { withFileTypes: true })) {
      const p = join(d, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.name.endsWith(".ts") && !e.name.endsWith(".test.ts")) out.push(relative(dir, p).replace(/\.ts$/, ""));
    }
  };
  walk(dir);
  return out.sort();
}

/** "scripts/e2e/tests/deploy/image.ts", "./tests/deploy/" or "deploy/image" to "deploy/image" or "deploy". */
export function normalize(arg: string): string {
  return arg
    .replace(/^\.\//, "")
    .replace(/^(scripts\/e2e\/)?tests\//, "")
    .replace(/\.ts$/, "")
    .replace(/\/+$/, "");
}

export function select(args: string[], all: string[], suites: Record<string, string[]>): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const add = (id: string) => {
    if (!seen.has(id)) {
      seen.add(id);
      out.push(id);
    }
  };
  const expand = (arg: string, from: string[]) => {
    if (suites[arg]) {
      if (from.includes(arg)) throw new Error(`Suite ${arg} includes itself (${[...from, arg].join(" > ")}).`);
      for (const a of suites[arg]) expand(a, [...from, arg]);
      return;
    }
    const a = normalize(arg);
    if (all.includes(a)) return add(a);
    const inFolder = all.filter((id) => id.startsWith(`${a}/`));
    if (inFolder.length) return inFolder.forEach(add);
    const folders = [...new Set(all.map((id) => id.split("/")[0]))];
    throw new Error(
      `"${arg}" isn't a suite, folder or test${from.length ? ` (in suite ${from.at(-1)})` : ""}. Suites: ${Object.keys(suites).join(", ")}. Folders: ${folders.join(", ")}.`,
    );
  };
  if (args.length === 0) throw new Error("Name a suite, folder or test to run.");
  for (const a of args) expand(a, []);
  return out;
}
