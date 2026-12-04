// Every machine, project and database a run makes is named
// pyoe2e-<run>-<part>. sweep removes only names of that form.

export const PREFIX = "pyoe2e";
const OURS = new RegExp(`^${PREFIX}-([a-z0-9]{6})-[a-z0-9][a-z0-9-]*$`);

/** A new run id: 6 lowercase letters and digits. */
export function runId(): string {
  const abc = "abcdefghijklmnopqrstuvwxyz0123456789";
  const bytes = crypto.getRandomValues(new Uint8Array(6));
  return Array.from(bytes, (b) => abc[b % abc.length]).join("");
}

/** pyoe2e-<run>-<part>, lowercase letters, digits and dashes, at most 63 characters. */
export function nameFor(run: string, part: string): string {
  if (!/^[a-z0-9]{6}$/.test(run)) throw new Error(`"${run}" isn't a run id.`);
  const clean = part
    .toLowerCase()
    .replace(/[^a-z0-9-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  if (!clean) throw new Error(`"${part}" has no letters or digits for a name.`);
  return `${PREFIX}-${run}-${clean}`.slice(0, 63).replace(/-+$/, "");
}

/** Whether a name is one a run made. With `run`, only that run's. */
export function isOurs(name: string, run?: string): boolean {
  const m = OURS.exec(name);
  return m !== null && (run === undefined || m[1] === run);
}

/** The run id in one of our names, or null. */
export function runOf(name: string): string | null {
  return OURS.exec(name)?.[1] ?? null;
}
