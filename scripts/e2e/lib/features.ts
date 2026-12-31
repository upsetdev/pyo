// Features some tests check, and the first release that has each. A test
// or step that needs one is skipped, with the reason below, on an older
// Pyo. `since: null` is a feature on a branch that no release has yet:
// --with <feature> turns it on by hand (for a build of that branch).
//
// When a release ships one, set its version here.

export const FEATURES: Record<string, { since: string | null; about: string }> = {
  "gateway-hardening": {
    since: null,
    about: "post-quantum key exchange and listener limits on Pyo Gateway (feat/gateway-hardening)",
  },
  "outbound-server": {
    since: null,
    about: "a service's outbound server (feat/outbound-server)",
  },
};

/** Compares X.Y.Z versions. Pre-release suffixes are ignored. */
export function compareVersions(a: string, b: string): number {
  const parts = (v: string) => v.replace(/^v/, "").split("-")[0].split(".").map((n) => Number.parseInt(n, 10) || 0);
  const [x, y] = [parts(a), parts(b)];
  for (let i = 0; i < 3; i++) {
    const d = (x[i] ?? 0) - (y[i] ?? 0);
    if (d !== 0) return Math.sign(d);
  }
  return 0;
}

/** null when the version has the feature, else why not. */
export function missingFeature(feature: string, version: string, forced: string[]): string | null {
  if (forced.includes(feature)) return null;
  const f = FEATURES[feature];
  if (!f) return `"${feature}" isn't in features.ts`;
  if (f.since === null) return `needs ${f.about}, which no release has yet (--with ${feature} turns it on)`;
  if (compareVersions(version, f.since) < 0) return `needs ${f.about}, from Pyo ${f.since} (this is ${version})`;
  return null;
}
