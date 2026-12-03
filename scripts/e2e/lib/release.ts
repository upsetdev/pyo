// Pyo's published releases: their release.json and the one before a
// version.

import { compareVersions } from "./features";

export const RELEASES = "https://github.com/upsetdev/pyo/releases/download";
/** Each release's scripts, as pyo.dev serves them (RELEASING.md, "Install scripts on pyo.dev"). */
export const SCRIPTS = "https://pyo.dev/v";
const API = "https://api.github.com/repos/upsetdev/pyo/releases?per_page=100";

/** A release version install.sh takes: X.Y.Z, no -rc.N (install.sh valid_version). */
export function isReleaseVersion(v: string): boolean {
  return /^\d+\.\d+\.\d+$/.test(v);
}

export async function releaseJson(version: string): Promise<any> {
  const res = await fetch(`${RELEASES}/v${version}/release.json`, { signal: AbortSignal.timeout(60_000) });
  if (res.status === 404) throw new Error(`There's no Pyo release ${version}.`);
  if (!res.ok) throw new Error(`release.json of ${version}: GitHub answered ${res.status}.`);
  return res.json();
}

/** The newest stable release before `version`, from GitHub's list. */
export async function previousRelease(version: string, list?: string[]): Promise<string> {
  const tags =
    list ??
    ((await (await fetch(API, { signal: AbortSignal.timeout(60_000) })).json()) as any[])
      .filter((r) => !r.draft && !r.prerelease)
      .map((r) => String(r.tag_name).replace(/^v/, ""));
  const older = tags.filter((t) => isReleaseVersion(t) && compareVersions(t, version) < 0).sort(compareVersions);
  const prev = older.at(-1);
  if (!prev) throw new Error(`There's no stable release before ${version}.`);
  return prev;
}
