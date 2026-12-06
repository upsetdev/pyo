// A fresh install on one machine: the release's install.sh, the first
// sign-in and an API key (lib/install.ts, as the shared Pyo every other
// test uses). Then what a new admin sees: the dashboard, the API with the
// key, Pyo's own cluster and its server.

import { check, equal } from "../../lib/expect";
import { get } from "../../lib/http";
import type { Test } from "../../lib/types";

export default {
  name: "Install Pyo on one machine",
  needs: { pyo: true },
  tags: ["install"],
  timeoutMs: 45 * 60_000,
  async run(ctx) {
    const pyo = ctx.pyo;
    await ctx.step("the API says the version asked for", async () => {
      equal((await pyo.api.meta()).version, ctx.run.version, "version");
    });
    await ctx.step("the dashboard answers", async () => {
      const a = await get(`${pyo.url}/`, { insecure: pyo.insecureTls, timeoutMs: 20_000 });
      equal(a.status, 200, `GET ${pyo.url}/`);
      check(a.body.toLowerCase().includes("<html"), "The dashboard's page isn't HTML.");
    });
    await ctx.step("the API key reads the state", async () => {
      const s = await pyo.api.state();
      check(Array.isArray(s.teams) && s.teams.length === 1, `Expected one team, got ${s.teams?.length}.`);
      equal(s.clusters[0].status, "connected", "Pyo's own cluster");
    });
    await ctx.step("its server is ready", async () => {
      const s = await pyo.api.state();
      const mine = (s.servers ?? []).filter((x: any) => x.clusterId === pyo.clusterId);
      equal(mine.length, 1, "servers in the cluster");
      equal(mine[0].status, "ready", `server ${mine[0].name}`);
    });
    await ctx.step("the CLI signs in with the key", async () => {
      const cli = await pyo.cli();
      const r = await cli.run(["whoami"]);
      check(r.stdout.includes("e2e@example.com"), `pyo whoami: ${r.stdout.trim() || r.stderr.trim()}`);
    });
  },
} satisfies Test;
