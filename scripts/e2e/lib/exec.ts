// Commands on this host, with a time limit. Output comes back with the
// run's secrets hidden.

import { hide } from "./secrets";
import type { ExecOptions, ExecResult } from "./types";

export type LocalOptions = ExecOptions & {
  env?: Record<string, string | undefined>;
  cwd?: string;
  /** A file of this host sent to stdin, instead of `stdin`. */
  stdinFile?: string;
};

export async function sh(argv: string[], opts: LocalOptions = {}): Promise<ExecResult> {
  const timeout = opts.timeoutMs ?? 10 * 60_000;
  const proc = Bun.spawn(argv, {
    stdin: opts.stdinFile ? Bun.file(opts.stdinFile) : opts.stdin === undefined ? "ignore" : new TextEncoder().encode(opts.stdin),
    stdout: "pipe",
    stderr: "pipe",
    cwd: opts.cwd,
    env: opts.env ? { ...process.env, ...opts.env } : process.env,
  });
  let timedOut = false;
  const timer = setTimeout(() => {
    timedOut = true;
    proc.kill("SIGTERM");
    setTimeout(() => proc.kill("SIGKILL"), 10_000).unref?.();
  }, timeout);
  const [stdout, stderr, code] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  clearTimeout(timer);
  const r = { code: timedOut ? 124 : code, stdout: hide(stdout), stderr: hide(stderr) };
  if (timedOut) r.stderr += `\n${argv[0]} took longer than ${Math.round(timeout / 1000)}s and was stopped.`;
  if ((opts.check ?? true) && r.code !== 0) throw new Error(failure(argv[0], r));
  return r;
}

/** "<what> failed (exit N): <last lines of stderr, else stdout>". */
export function failure(what: string, r: ExecResult): string {
  const text = (r.stderr.trim() || r.stdout.trim()).split("\n").slice(-5).join("\n");
  return `${what} failed (exit ${r.code})${text ? `: ${text}` : ""}`;
}

/** Whether a command is on PATH (or a path to a file that exists). */
export function have(cmd: string): boolean {
  return Bun.which(cmd) !== null;
}
