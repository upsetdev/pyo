// An update from the release before --version, under traffic: install
// that release on a machine of its own, deploy a service, send it
// requests, update with --version's install.sh, and count the requests
// that failed. Pass: none failed.

import { deployCompose, ECHO_IMAGE, waitLive } from "../../lib/deploy";
import { atMost, check, equal } from "../../lib/expect";
import { answers, sampler } from "../../lib/http";
import { connectPyo, runInstallSh, signIn } from "../../lib/install";
import { previousRelease } from "../../lib/release";
import type { Ctx, Pyo, Test } from "../../lib/types";
import { waitFor } from "../../lib/wait";

export default {
  name: "Update from the previous release without failed requests",
  needs: { machines: 1, size: "medium" },
  tags: ["upgrade"],
  timeoutMs: 75 * 60_000,
  async run(ctx) {
    const m = ctx.machines[0];
    const from = process.env.PYO_E2E_FROM || (await previousRelease(ctx.run.version));
    ctx.log(`Updating from ${from} to ${ctx.run.version}`);
    const log = ctx.log;

    const pyo = await ctx.step(`install ${from}`, async () => {
      await runInstallSh(m, from, log);
      const key = await signIn(m, ctx.run.id);
      return connectPyo(m, key, { tmp: ctx.run.tmp, log });
    });
    // This test's own Pyo, for the deploy helpers.
    const own: Ctx = Object.create(ctx, { pyo: { get: () => pyo as Pyo } });
    const name = ctx.name("upgrade");
    const host = pyo!.nipHost(name);
    const project = await ctx.step("deploy a service", () =>
      deployCompose(own, name, `services:\n  web:\n    image: ${ECHO_IMAGE}\n    ports: ["80"]\n`, { web: host }),
    );
    await ctx.step("it answers over HTTPS", () => waitLive(own, project!, host));

    await ctx.step(`update to ${ctx.run.version} under traffic`, async () => {
      const url = `https://${host}/`;
      const s = sampler(url, { rate: 5, insecure: pyo!.insecureTls });
      await Bun.sleep(10_000);
      let updateError: unknown = null;
      try {
        await runInstallSh(m, ctx.run.version, log);
        await waitFor(`Pyo says ${ctx.run.version}`, async () => (await pyo!.api.meta()).version === ctx.run.version, { timeoutMs: 10 * 60_000, log });
        // Rollouts after the upgrader (agent, gateway) settle.
        await Bun.sleep(60_000);
      } catch (e) {
        updateError = e;
      }
      const out = await s.stop();
      ctx.log(`${out.sent} requests during the update, ${out.failed} failed`);
      for (const f of out.failures.slice(0, 10)) ctx.log(`  at ${(f.atMs / 1000).toFixed(1)}s: ${f.why}`);
      if (updateError) throw updateError;
      check(out.sent > 100, `Only ${out.sent} requests were sent.`);
      atMost(out.failed, 0, `failed requests of ${out.sent}`);
    });
    await ctx.step("the service and the API answer after", async () => {
      check(await answers(`https://${host}/`, { insecure: pyo!.insecureTls }), `https://${host}/ doesn't answer 200 after the update.`);
      equal((await pyo!.api.state()).clusters[0].status, "connected", "Pyo's own cluster");
    });
  },
} satisfies Test;
