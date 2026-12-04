// Wraps scripts/gateway-routes-e2e.sh: redirects, header rules and path
// routes of Pyo Gateway on the shared Pyo, with the pyo CLI of its
// version. Its header asks for a cluster whose free domains Let's Encrypt
// reaches, so it runs only on machines with public addresses.
// TODO(unverified): its own checks use curl -k, so it may pass on
// multipass too. Not tried.

import { runScript } from "../../lib/wrap";
import type { Test } from "../../lib/types";

export default {
  name: "Gateway redirects, headers and routes (scripts/gateway-routes-e2e.sh)",
  needs: { pyo: true, publicMachines: true, commands: ["curl", "jq"] },
  tags: ["gateway", "wrapper"],
  async run(ctx) {
    const cli = await ctx.pyo.cli();
    await runScript(ctx, ["bash", "scripts/gateway-routes-e2e.sh"], {
      env: { PYO_URL: ctx.pyo.url, PYO_API_KEY: ctx.pyo.apiKey(), PYO_BIN: cli.bin, PYO_NO_UPDATE_CHECK: "1" },
      timeoutMs: 30 * 60_000,
    });
  },
} satisfies Test;
