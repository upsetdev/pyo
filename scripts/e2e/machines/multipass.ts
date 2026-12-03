// Throwaway KVM VMs with multipass, on this host. Their addresses are on
// multipass's private network: this host reaches them, the internet
// doesn't. So no Let's Encrypt certificates, and HTTPS checks don't check
// the certificate.

import { readFileSync } from "node:fs";
import { failure, have, sh } from "../lib/exec";
import { waitFor } from "../lib/wait";
import type { ExecOptions, Machine, MachineSource, Size } from "../lib/types";

const SIZES: Record<Size, { cpus: number; memoryGb: number; disk: string }> = {
  small: { cpus: 2, memoryGb: 2, disk: "15G" },
  medium: { cpus: 2, memoryGb: 4, disk: "25G" },
  large: { cpus: 4, memoryGb: 8, disk: "40G" },
};
const IMAGE = process.env.PYO_E2E_VM_IMAGE ?? "24.04";

export function multipass(): MachineSource {
  const machine = (name: string, address: string): Machine => ({
    name,
    address,
    public: false,
    exec: (script: string, opts: ExecOptions = {}) => sh(["multipass", "exec", name, "--", "sudo", "bash", "-s"], { ...opts, stdin: script }),
    async copy(local, remote) {
      // multipass is a snap: it can't read this host's /tmp, so the file goes over stdin.
      const tmp = `/home/ubuntu/.pyoe2e-copy`;
      await sh(["multipass", "transfer", "-", `${name}:${tmp}`], { stdinFile: local });
      await sh(["multipass", "exec", name, "--", "sudo", "install", "-m", "600", "-D", tmp, remote]);
      await sh(["multipass", "exec", name, "--", "rm", "-f", tmp]);
    },
  });

  return {
    kind: "multipass",
    public: false,
    async unavailable() {
      return have("multipass") ? null : "multipass isn't installed on this host";
    },
    async create(names, size) {
      const s = SIZES[size];
      const out: Machine[] = [];
      for (const name of names) {
        const free = availableGb();
        if (free < s.memoryGb + 2) throw new Error(`A ${size} VM needs ${s.memoryGb} GB of memory and 2 GB to spare. This host has ${free} GB available.`);
        const r = await sh(["multipass", "launch", IMAGE, "--name", name, "--cpus", String(s.cpus), "--memory", `${s.memoryGb}G`, "--disk", s.disk], {
          timeoutMs: 15 * 60_000,
          check: false,
        });
        if (r.code !== 0) throw new Error(failure(`multipass launch ${name}`, r));
        const address = await waitFor(
          `${name} has an address`,
          async () => {
            const info = JSON.parse((await sh(["multipass", "info", name, "--format", "json"])).stdout);
            return info.info?.[name]?.ipv4?.[0] as string | undefined;
          },
          { timeoutMs: 120_000, everyMs: 3000 },
        );
        out.push(machine(name, address));
      }
      return out;
    },
    async destroy(m) {
      await this.remove(m.name);
    },
    async list() {
      const r = await sh(["multipass", "list", "--format", "json"]);
      return (JSON.parse(r.stdout).list ?? []).map((v: any) => String(v.name));
    },
    async remove(name) {
      await sh(["multipass", "delete", "--purge", name], { timeoutMs: 5 * 60_000 });
    },
  };
}

/** MemAvailable in whole GB. */
function availableGb(): number {
  const m = /^MemAvailable:\s+(\d+) kB/m.exec(readFileSync("/proc/meminfo", "utf8"));
  return m ? Math.floor(Number(m[1]) / 1048576) : 0;
}
