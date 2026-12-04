// Throwaway Hetzner Cloud servers, with public addresses. The API token
// comes from PYO_E2E_HETZNER_TOKEN only and is never logged. Everything
// made is named with the run prefix and labelled pyo-e2e=true; sweep
// removes only what has both. Each run makes its own SSH key (a new
// ed25519 key in the run's temporary folder) and deletes it at the end.

import { existsSync } from "node:fs";
import { join } from "node:path";
import { have, sh } from "../lib/exec";
import { isOurs } from "../lib/names";
import { addSecret } from "../lib/secrets";
import { waitFor } from "../lib/wait";
import type { ExecOptions, Machine, MachineSource, Size } from "../lib/types";

const API = "https://api.hetzner.cloud/v1";
const LABEL = "pyo-e2e";
// TODO(unverified): server type names change over time at Hetzner
// (cx22 became cx23 in 2025). Check them in the console before the first
// run, and override with PYO_E2E_HETZNER_TYPE_SMALL / _MEDIUM / _LARGE.
const TYPES: Record<Size, string> = {
  small: process.env.PYO_E2E_HETZNER_TYPE_SMALL ?? "cx23",
  medium: process.env.PYO_E2E_HETZNER_TYPE_MEDIUM ?? "cx33",
  large: process.env.PYO_E2E_HETZNER_TYPE_LARGE ?? "cx43",
};
const LOCATION = process.env.PYO_E2E_HETZNER_LOCATION ?? "nbg1";

export function hetzner(run: string, tmp: string): MachineSource {
  const token = process.env.PYO_E2E_HETZNER_TOKEN ?? "";
  addSecret(token);
  const keyPath = join(tmp, "hetzner-ssh-key");
  const knownHosts = join(tmp, "hetzner-known-hosts");
  let keyId: number | null = null;

  const api = async (method: string, path: string, body?: unknown): Promise<any> => {
    const res = await fetch(`${API}${path}`, {
      method,
      headers: { authorization: `Bearer ${token}`, ...(body ? { "content-type": "application/json" } : {}) },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(60_000),
    });
    const json: any = res.status === 204 ? null : await res.json().catch(() => null);
    if (!res.ok) throw new Error(`Hetzner ${method} ${path} answered ${res.status}: ${json?.error?.message ?? "no message"}`);
    return json;
  };
  const ssh = (address: string) => ["ssh", "-i", keyPath, "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=accept-new", "-o", `UserKnownHostsFile=${knownHosts}`, "-o", "ConnectTimeout=10", `root@${address}`];
  const machine = (name: string, address: string): Machine => ({
    name,
    address,
    public: true,
    exec: (script: string, opts: ExecOptions = {}) => sh([...ssh(address), "bash", "-s"], { ...opts, stdin: script }),
    async copy(local, remote) {
      await sh([...ssh(address), `install -m 600 -D /dev/stdin '${remote.replace(/'/g, "'\\''")}'`], { stdinFile: local });
    },
  });
  const ensureKey = async () => {
    if (keyId !== null) return keyId;
    if (!existsSync(keyPath)) await sh(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", `pyoe2e-${run}`, "-f", keyPath]);
    const pub = await Bun.file(`${keyPath}.pub`).text();
    const r = await api("POST", "/ssh_keys", { name: `pyoe2e-${run}-sshkey`, public_key: pub.trim(), labels: { [LABEL]: "true", "pyo-e2e-run": run } });
    keyId = r.ssh_key.id as number;
    return keyId;
  };
  const byName = async (kind: "servers" | "ssh_keys", name: string) => (await api("GET", `/${kind}?name=${encodeURIComponent(name)}`))[kind]?.[0];
  const labelled = async (kind: "servers" | "ssh_keys") => {
    const out: any[] = [];
    for (let page = 1; ; page++) {
      const r = await api("GET", `/${kind}?label_selector=${LABEL}%3Dtrue&per_page=50&page=${page}`);
      out.push(...r[kind]);
      if (!r.meta?.pagination?.next_page) return out;
    }
  };

  return {
    kind: "hetzner",
    public: true,
    async unavailable() {
      if (!token) return "Set PYO_E2E_HETZNER_TOKEN to a Hetzner Cloud API token of a project for tests";
      if (!have("ssh") || !have("ssh-keygen")) return "ssh and ssh-keygen are needed for Hetzner servers";
      return null;
    },
    async create(names, size) {
      const key = await ensureKey();
      const out: Machine[] = [];
      for (const name of names) {
        const r = await api("POST", "/servers", {
          name,
          server_type: TYPES[size],
          image: "ubuntu-24.04",
          location: LOCATION,
          ssh_keys: [key],
          labels: { [LABEL]: "true", "pyo-e2e-run": run },
          public_net: { enable_ipv4: true, enable_ipv6: true },
        });
        const id = r.server.id as number;
        const address = r.server.public_net.ipv4.ip as string;
        await waitFor(`${name} is running`, async () => (await api("GET", `/servers/${id}`)).server.status === "running", { timeoutMs: 5 * 60_000 });
        const m = machine(name, address);
        await waitFor(`${name} answers over SSH`, async () => (await m.exec("true", { check: false, timeoutMs: 20_000 })).code === 0, { timeoutMs: 5 * 60_000 });
        out.push(m);
      }
      return out;
    },
    async destroy(m) {
      await this.remove(m.name);
    },
    async list() {
      const [servers, keys] = await Promise.all([labelled("servers"), labelled("ssh_keys")]);
      return [...servers, ...keys].map((x) => String(x.name));
    },
    async remove(name) {
      if (!isOurs(name)) throw new Error(`${name} isn't a name this runner made. It's left alone.`);
      for (const kind of ["servers", "ssh_keys"] as const) {
        const x = await byName(kind, name);
        if (x && x.labels?.[LABEL] === "true") await api("DELETE", `/${kind}/${x.id}`);
      }
    },
    async close() {
      if (keyId !== null) await api("DELETE", `/ssh_keys/${keyId}`);
      keyId = null;
    },
  };
}
