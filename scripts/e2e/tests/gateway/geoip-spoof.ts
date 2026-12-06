// Wraps scripts/geoip-spoof-e2e.sh: country rules against a real Envoy in
// docker on this host, with Pyo's pinned GeoIP database. It checks this
// checkout's config, not --version, and needs no machine.

import { runScript } from "../../lib/wrap";
import type { Test } from "../../lib/types";

export default {
  name: "Country rules can't be spoofed, on a local Envoy (scripts/geoip-spoof-e2e.sh)",
  needs: { commands: ["docker", "curl", "sha256sum", "tar"] },
  tags: ["gateway", "wrapper", "local"],
  async run(ctx) {
    await runScript(ctx, ["bash", "scripts/geoip-spoof-e2e.sh"], { timeoutMs: 15 * 60_000 });
  },
} satisfies Test;
