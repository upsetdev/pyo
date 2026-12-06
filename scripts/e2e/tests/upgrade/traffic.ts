// Wraps scripts/update-traffic-e2e.sh fast: what visitors lose while
// Pyo's inbound path restarts (Envoy, the WAF, the tunnel connector, the
// agent, k3s), on --version. The script makes and deletes its own
// multipass VMs, named with this run's prefix (PYO_E2E_VM_PREFIX), so
// sweep finds them if it crashes. Its tunnel leg runs only with
// PYO_E2E_CF_TOKEN (a Cloudflare token for one throwaway zone).

import { runScript } from "../../lib/wrap";
import type { Test } from "../../lib/types";

export default {
  name: "Traffic through restarts of the inbound path (scripts/update-traffic-e2e.sh fast)",
  needs: { source: "multipass", commands: ["multipass", "python3", "curl", "jq"] },
  tags: ["upgrade", "gateway", "wrapper"],
  timeoutMs: 60 * 60_000,
  async run(ctx) {
    const out = `${ctx.run.tmp}/update-traffic`;
    await runScript(ctx, ["bash", "scripts/update-traffic-e2e.sh", "fast", "--from", ctx.run.version, "--out", out], {
      env: { PYO_E2E_VM_PREFIX: ctx.name("zd") },
      timeoutMs: 55 * 60_000,
    });
  },
} satisfies Test;
