// Checks for tests. Each failure says what was expected and what came.

export class CheckError extends Error {}

export function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw new CheckError(message);
}

export function equal<T>(got: T, want: T, what: string): void {
  if (got !== want) throw new CheckError(`${what}: expected ${show(want)}, got ${show(got)}`);
}

export function atMost(got: number, max: number, what: string): void {
  if (got > max) throw new CheckError(`${what}: expected at most ${max}, got ${got}`);
}

export function includes(text: string, part: string, what: string): void {
  if (!text.includes(part)) throw new CheckError(`${what}: expected it to contain ${show(part)}, got ${show(text.slice(0, 200))}`);
}

function show(v: unknown): string {
  return typeof v === "string" ? JSON.stringify(v) : String(v);
}
