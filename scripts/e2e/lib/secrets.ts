// Secrets a run holds (API keys, tokens). Every log line and report goes
// through hide(), so none of them is ever written out.

const known = new Set<string>();

export function addSecret(value: string | undefined): void {
  if (value && value.length >= 6) known.add(value);
}

export function hide(text: string): string {
  let out = text;
  for (const s of known) out = out.split(s).join("•••");
  return out;
}

/** For tests only. */
export function clearSecrets(): void {
  known.clear();
}
