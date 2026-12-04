// waitFor: checks a condition until it holds, or fails with what it
// waited for and what it saw last.

export type WaitOptions = {
  timeoutMs: number;
  /** Between checks. Default 5 seconds. */
  everyMs?: number;
  /** Called with a line about once a minute while it waits. */
  log?: (line: string) => void;
  /** For tests: the clock and the pause. */
  now?: () => number;
  sleep?: (ms: number) => Promise<void>;
};

export class TimeoutError extends Error {}

/** Thrown by a check: stop waiting now (a deploy that failed won't succeed later). */
export class Fatal extends Error {}

/**
 * Calls `check` until it returns something other than false, null or
 * undefined, and returns that. A check that throws counts as "not yet":
 * its message is the "last seen" of the timeout error. A Fatal ends the
 * wait at once.
 */
export async function waitFor<T>(
  what: string,
  check: () => Promise<T | false | null | undefined> | T | false | null | undefined,
  opts: WaitOptions,
): Promise<T> {
  const now = opts.now ?? Date.now;
  const sleep = opts.sleep ?? ((ms: number) => Bun.sleep(ms));
  const every = opts.everyMs ?? 5000;
  const start = now();
  let last = "nothing yet";
  let told = start;
  for (;;) {
    try {
      const v = await check();
      if (v !== false && v !== null && v !== undefined) return v as T;
      last = "the check said no";
    } catch (e) {
      if (e instanceof Fatal) throw e;
      last = e instanceof Error ? e.message.split("\n")[0] : String(e);
    }
    const spent = now() - start;
    if (spent >= opts.timeoutMs) {
      throw new TimeoutError(`Gave up after ${duration(opts.timeoutMs)} waiting until ${what}. Last check: ${last}`);
    }
    if (opts.log && now() - told >= 60_000) {
      told = now();
      opts.log(`Still waiting until ${what} (${duration(spent)})`);
    }
    await sleep(Math.min(every, Math.max(0, opts.timeoutMs - spent)));
  }
}

/** 0.4s, 12s, 2m10s, 1h02m. */
export function duration(ms: number): string {
  if (ms < 10_000) return `${(ms / 1000).toFixed(1).replace(/\.0$/, "")}s`;
  const s = Math.round(ms / 1000);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h${String(m % 60).padStart(2, "0")}m`;
}
