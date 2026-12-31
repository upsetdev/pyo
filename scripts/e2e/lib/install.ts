// Installing a Pyo release on a machine with its install.sh, the first
// sign-in, and an API key: what a test needs to talk to it.
//
// The admin's session stays on the server (/root/.pyoe2e/jar, mode 600):
// ops the API refuses for API keys (Tailscale setup) are sent there, to
// 127.0.0.1:8000, as the dashboard sends them. Only the API key leaves
// the server.

import { join } from "node:path";
import { Api } from "./api";
import { Cli, cliBinary } from "./cli";
import { failure } from "./exec";
import { installShUrl, isCandidate, isInstallable, releaseJson } from "./release";
import { addSecret } from "./secrets";
import type { Machine, Pyo } from "./types";
import { waitFor } from "./wait";

type Log = (line: string) => void;

/**
 * Runs the release's install.sh on the machine: a fresh install, or an
 * update of the Pyo there. install.sh is fetched (pyo.dev, or a candidate's
 * GitHub pre-release with --allow-rc) and checked
 * against the release's release.json (install.sh then checks
 * release.json's signature itself).
 */
export async function runInstallSh(m: Machine, version: string, log: Log): Promise<void> {
  if (!isInstallable(version)) throw new Error(`"${version}" isn't a release like 0.52.0 or a release candidate like 0.53.0-rc.1.`);
  const allowRc = isCandidate(version) ? " --allow-rc" : "";
  const sum = (await releaseJson(version)).scripts?.["install.sh"];
  if (!/^[0-9a-f]{64}$/.test(sum ?? "")) throw new Error(`The release.json of ${version} doesn't list its install.sh.`);
  log(`Running install.sh ${version} on ${m.name}`);
  const r = await m.exec(
    `set -euo pipefail
cd /root
curl -fsSL --proto '=https' --max-time 120 -o install.sh '${installShUrl(version)}'
[ "$(sha256sum install.sh | cut -d' ' -f1)" = '${sum}' ] || { echo "install.sh isn't the one release.json lists." >&2; exit 1; }
PYO_TELEMETRY=off bash install.sh --version '${version}'${allowRc} --yes </dev/null
`,
    { timeoutMs: 40 * 60_000, check: false },
  );
  if (r.code !== 0) throw new Error(failure(`install.sh ${version} on ${m.name}`, r));
}

/**
 * The first sign-in with the admin password install.sh made, a new
 * password for the admin, and a full-access API key. As
 * scripts/update-traffic-e2e.sh does it.
 */
export async function signIn(m: Machine, run: string): Promise<string> {
  const r = await m.exec(
    `set -euo pipefail
umask 077
mkdir -p /root/.pyoe2e
t=/root/.pyoe2e
post() {
  curl -fsS -m 30 -o "$t/body" -b "$t/jar" -c "$t/jar" -H 'x-pyo-csrf: 1' -H 'Content-Type: application/json' \\
    --data @- "http://127.0.0.1:8000$1"
}
first=$(k3s kubectl -n pyo-system get secret pyo-admin -o jsonpath='{.data.password}' | base64 -d)
new=$(head -c 48 /dev/urandom | base64 | tr -dc A-Za-z0-9 | cut -c1-28)
printf '{"email":"admin@pyo.local","password":"%s"}' "$first" | post /api/auth/login
printf '{"name":"E2E","email":"e2e@example.com","password":"%s"}' "$new" | post /api/auth/setup
printf '{"op":"createApiToken","id":"tok_e2e${run}%s","name":"pyoe2e-${run}"}' "$(head -c 4 /dev/urandom | od -An -tx1 | tr -d ' \\n')" |
  post /api/v1/ops
sed -n 's/.*"token":"\\([^"]*\\)".*/\\1/p' "$t/body"
rm -f "$t/body"
`,
    { check: false, timeoutMs: 120_000 },
  );
  const key = r.stdout.trim();
  if (r.code !== 0 || !key) throw new Error(failure(`Signing in to Pyo on ${m.name}`, { ...r, stdout: "" }));
  addSecret(key);
  return key;
}

/** Where this host reaches Pyo: its HTTPS address on a public machine, :8000 on a private network. */
async function urlOf(m: Machine, log: Log): Promise<string> {
  if (!m.public) return `http://${m.address}:8000`;
  // install.sh's addresses.sh reads the same: meta's publicUrl, https://pyo.<public IP>.nip.io.
  return waitFor(
    `Pyo on ${m.name} has its HTTPS address`,
    async () => {
      const r = await m.exec("curl -fsS -m 5 http://127.0.0.1:8000/api/v1/meta", { check: false });
      const url = r.code === 0 ? (JSON.parse(r.stdout).publicUrl as string | null) : null;
      if (!url) return null;
      const res = await fetch(`${url}/api/v1/meta`, { signal: AbortSignal.timeout(10_000) });
      return res.ok ? url.replace(/\/+$/, "") : null;
    },
    { timeoutMs: 10 * 60_000, log },
  );
}

/** A Pyo on the machine, installed now, ready for tests. */
export async function installPyo(m: Machine, version: string, opts: { run: string; tmp: string; log: Log }): Promise<Pyo> {
  await runInstallSh(m, version, opts.log);
  const key = await signIn(m, opts.run);
  return connectPyo(m, key, opts);
}

/** The Pyo handle of an installed Pyo, once its cluster is connected. */
export async function connectPyo(m: Machine, key: string, opts: { tmp: string; log: Log }): Promise<Pyo> {
  const url = await urlOf(m, opts.log);
  const api = new Api(url, key);
  const state = await waitFor(
    "Pyo's own cluster is connected",
    async () => {
      const s = await api.state();
      return s.clusters?.[0]?.status === "connected" && s.teams?.[0] ? s : null;
    },
    { timeoutMs: 10 * 60_000, log: opts.log },
  );
  const version = (await api.meta()).version;
  let cli: Promise<Cli> | null = null;
  return {
    url,
    version,
    machine: m,
    teamId: state.teams[0].id,
    clusterId: state.clusters[0].id,
    insecureTls: !m.public,
    api,
    cli: () => (cli ??= cliBinary(version, join(opts.tmp, "cli")).then((bin) => new Cli(bin, url, key))),
    dashboardOp: (body) => dashboardOp(m, body),
    nipHost: (label) => `${label}.${m.address.replace(/\./g, "-")}.nip.io`,
    apiKey: () => key,
  };
}

/** An op as the dashboard sends it, with the admin's session kept on the server. The body goes on stdin. */
async function dashboardOp(m: Machine, body: Record<string, unknown>): Promise<any> {
  const json = JSON.stringify(body);
  if (json.includes("PYOE2E_BODY")) throw new Error("The op's body can't contain PYOE2E_BODY.");
  const r = await m.exec(
    `set -euo pipefail
curl -sS -m 300 -w '\\n%{http_code}' -b /root/.pyoe2e/jar -c /root/.pyoe2e/jar -H 'x-pyo-csrf: 1' -H 'Content-Type: application/json' \\
  --data-binary @- http://127.0.0.1:8000/api/v1/ops <<'PYOE2E_BODY'
${json}
PYOE2E_BODY
`,
    { check: false, timeoutMs: 6 * 60_000 },
  );
  const lines = r.stdout.trimEnd().split("\n");
  const status = Number(lines.pop());
  const text = lines.join("\n");
  let out: any = text;
  try {
    out = JSON.parse(text);
  } catch {}
  if (r.code !== 0 || !(status >= 200 && status < 300)) {
    throw new Error(`Dashboard op ${String(body.op)} answered ${status || r.code}: ${out?.error ?? text.slice(0, 300)}`);
  }
  return out;
}
