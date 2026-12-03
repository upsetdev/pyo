// Wraps scripts/cdn-gate-e2e.sh: the "Behind Cloudflare" gate against a
// real Envoy in docker on this host. It checks this checkout's Envoy
// config, not --version, and needs no machine.

import { runScript } from "../../lib/wrap";
import type { Test } from "../../lib/types";

export default {
  name: "Behind-CDN gate on a local Envoy (scripts/cdn-gate-e2e.sh)",
  needs: { commands: ["docker"] },
  tags: ["gateway", "wrapper", "local"],
  async run(ctx) {
    await runScript(ctx, ["bash", "scripts/cdn-gate-e2e.sh"], { timeoutMs: 15 * 60_000 });
  },
} satisfies Test;
