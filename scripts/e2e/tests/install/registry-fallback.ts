// Wraps scripts/registry-fallback-e2e.sh on a fresh machine of its own:
// k3s with Pyo's registries.yaml, and images from Docker Hub while ghcr.io
// is blocked. The script installs and removes k3s and edits /etc/hosts,
// so it runs as root on a throwaway machine only, never on this host. It
// checks this checkout's install.sh, not --version. PYO_E2E_REF (an image
// of Pyo's by digest) turns on its step 4.

import { join } from "node:path";
import { failure, sh } from "../../lib/exec";
import type { Test } from "../../lib/types";

const FILES = ["scripts/registry-fallback-e2e.sh", "deploy/install.sh", "deploy/k3s.env", "deploy/mirrors.txt"];

export default {
  name: "Registry fallback to Docker Hub on a fresh k3s (scripts/registry-fallback-e2e.sh)",
  needs: { machines: 1, size: "small", commands: ["tar"] },
  tags: ["install", "wrapper"],
  async run(ctx) {
    const m = ctx.machines[0];
    const tarball = join(ctx.run.tmp, "registry-fallback.tgz");
    await ctx.step("copy the script and its files", async () => {
      await sh(["tar", "-czf", tarball, "-C", ctx.run.repo, ...FILES]);
      await m.copy(tarball, "/root/pyoe2e/files.tgz");
      await m.exec("set -e; cd /root/pyoe2e && tar -xzf files.tgz");
    });
    await ctx.step("run it as root", async () => {
      const ref = process.env.PYO_E2E_REF;
      const env = ref && /^ghcr\.io\/upsetdev\/pyo-[a-z0-9-]+@sha256:[0-9a-f]{64}$/.test(ref) ? `export PYO_E2E_REF='${ref}'\n` : "";
      if (!env) ctx.log("PYO_E2E_REF isn't set: the script skips its step 4.");
      const r = await m.exec(`${env}cd /root/pyoe2e && bash scripts/registry-fallback-e2e.sh`, { check: false, timeoutMs: 30 * 60_000 });
      for (const l of `${r.stdout}\n${r.stderr}`.trim().split("\n")) ctx.log(`| ${l}`);
      if (r.code !== 0) throw new Error(failure("registry-fallback-e2e.sh", r));
    });
  },
} satisfies Test;
