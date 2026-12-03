// Runs one of the repo's own e2e scripts as a test: its output goes to
// the test's log line by line, and a non-zero exit fails the test with
// its last lines.

import { hide } from "./secrets";
import type { Ctx } from "./types";

export async function runScript(
  ctx: Ctx,
  argv: string[],
  opts: { env?: Record<string, string>; cwd?: string; timeoutMs?: number } = {},
): Promise<void> {
  const proc = Bun.spawn(argv, {
    cwd: opts.cwd ?? ctx.run.repo,
    env: { ...process.env, ...opts.env },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const tail: string[] = [];
  const pump = async (stream: ReadableStream<Uint8Array>) => {
    let rest = "";
    for await (const chunk of stream as any) {
      rest += new TextDecoder().decode(chunk);
      const lines = rest.split("\n");
      rest = lines.pop() ?? "";
      for (const l of lines) line(l);
    }
    if (rest) line(rest);
  };
  const line = (l: string) => {
    const shown = hide(l);
    ctx.log(`| ${shown}`);
    tail.push(shown);
    if (tail.length > 5) tail.shift();
  };
  const timeout = opts.timeoutMs ?? 60 * 60_000;
  const timer = setTimeout(() => proc.kill("SIGTERM"), timeout);
  await Promise.all([pump(proc.stdout), pump(proc.stderr)]);
  const code = await proc.exited;
  clearTimeout(timer);
  if (code !== 0) {
    throw new Error(`${argv.slice(0, 2).join(" ")} failed (exit ${code}): ${tail.filter((l) => l.trim()).slice(-2).join(" / ")}`);
  }
}
