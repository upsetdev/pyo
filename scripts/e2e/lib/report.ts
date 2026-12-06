// The run's results: a table for the terminal, JSON and Markdown files,
// and a one-line summary for Telegram.

import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { hide } from "./secrets";
import type { TestResult } from "./types";
import { duration } from "./wait";

export type RunMeta = {
  run: string;
  version: string;
  machines: string;
  selection: string[];
  startedAt: string;
  finishedAt: string;
};

const MARK = { passed: "✅", failed: "❌", skipped: "⏭️" } as const;

export function counts(results: TestResult[]) {
  const c = { passed: 0, failed: 0, skipped: 0 };
  for (const r of results) c[r.status]++;
  return c;
}

/** One line per test: mark, id, time, and the failure or skip reason (first line, cut to fit). */
export function table(results: TestResult[], width = 120): string {
  const idW = Math.max(4, ...results.map((r) => r.id.length));
  const lines = results.map((r) => {
    const head = `${MARK[r.status]} ${r.id.padEnd(idW)}  ${duration(r.ms).padStart(6)}`;
    const note = r.note ? `  ${oneLine(r.note)}` : "";
    return cut(head + note, width);
  });
  const c = counts(results);
  lines.push("", `${c.passed} passed, ${c.failed} failed, ${c.skipped} skipped`);
  return hide(lines.join("\n"));
}

export function summary(meta: RunMeta, results: TestResult[]): string {
  const c = counts(results);
  const verdict = c.failed ? "failed" : "passed";
  return `pyo-e2e ${meta.selection.join(" ")} on Pyo ${meta.version} (${meta.machines}) ${verdict}: ${c.passed} passed, ${c.failed} failed, ${c.skipped} skipped`;
}

export function markdown(meta: RunMeta, results: TestResult[]): string {
  const c = counts(results);
  const out = [
    `# pyo-e2e run ${meta.run}`,
    "",
    `Pyo ${meta.version} on ${meta.machines}. Selection: ${meta.selection.join(", ")}.`,
    `Started ${meta.startedAt}, finished ${meta.finishedAt}.`,
    "",
    `${c.passed} passed, ${c.failed} failed, ${c.skipped} skipped.`,
    "",
    "| | Test | Time | Note |",
    "|---|---|---|---|",
    ...results.map((r) => `| ${MARK[r.status]} | ${r.id} | ${duration(r.ms)} | ${cell(r.note ?? "")} |`),
  ];
  for (const r of results.filter((x) => x.steps.length)) {
    out.push("", `## ${r.id}`, "", r.name, "");
    for (const s of r.steps) out.push(`- ${MARK[s.status]} ${s.name} (${duration(s.ms)})${s.note ? `: ${oneLine(s.note)}` : ""}`);
  }
  return hide(out.join("\n") + "\n");
}

/** report.json, report.md and logs/<test>.log in `dir`. */
export function writeReport(dir: string, meta: RunMeta, results: (TestResult & { log?: string[] })[]): void {
  mkdirSync(join(dir, "logs"), { recursive: true });
  const plain = results.map(({ log, ...r }) => r);
  writeFileSync(join(dir, "report.json"), hide(JSON.stringify({ ...meta, counts: counts(results), results: plain }, null, 2)) + "\n");
  writeFileSync(join(dir, "report.md"), markdown(meta, results));
  for (const r of results) {
    if (r.log?.length) writeFileSync(join(dir, "logs", `${r.id.replace(/\//g, "-")}.log`), hide(r.log.join("\n")) + "\n");
  }
}

function oneLine(s: string): string {
  return s.split("\n")[0].trim();
}
function cell(s: string): string {
  return oneLine(s).replace(/\|/g, "\\|");
}
function cut(s: string, width: number): string {
  const chars = [...s];
  return chars.length <= width ? s : `${chars.slice(0, width - 1).join("")}…`;
}
