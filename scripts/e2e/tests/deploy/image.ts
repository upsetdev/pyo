// A small public image as a service with a nip.io domain: it answers over
// HTTPS, and a redeploy loses no request. Requests go at 5 a second, each
// on a new connection, with no retries, for the whole rollout.

import { atMost, check, equal } from "../../lib/expect";
import { ECHO_IMAGE, deployCompose, redeploy, waitLive } from "../../lib/deploy";
import { get, sampler } from "../../lib/http";
import type { Test } from "../../lib/types";

export default {
  name: "Deploy an image with a nip.io domain, redeploy without failed requests",
  needs: { pyo: true },
  tags: ["deploy", "gateway"],
  async run(ctx) {
    const pyo = ctx.pyo;
    const name = ctx.name("image");
    const host = pyo.nipHost(name);
    const url = `https://${host}/`;
    const compose = `services:\n  web:\n    image: ${ECHO_IMAGE}\n    ports: ["80"]\n`;

    const project = await ctx.step("deploy the project", () => deployCompose(ctx, name, compose, { web: host }));
    await ctx.step("the domain answers over HTTPS", () => waitLive(ctx, project!, host));
    await ctx.step("the service gets the request", async () => {
      const a = await get(url, { insecure: pyo.insecureTls });
      equal(a.status, 200, url);
      check(/^Hostname: /m.test(a.body), `The echo service didn't answer: ${a.body.slice(0, 100)}`);
    });
    // A name on a private address gets no real certificate, so Pyo doesn't
    // redirect it (deploy.rs private_host): plain HTTP answers there.
    await ctx.step(pyo.insecureTls ? "plain HTTP answers on a private address" : "plain HTTP goes to HTTPS", async () => {
      const a = await get(`http://${host}/x`);
      if (pyo.insecureTls) {
        equal(a.status, 200, `http://${host}/x`);
        return;
      }
      check([301, 302, 307, 308].includes(a.status), `http://${host}/x answered ${a.status}`);
      equal(a.headers.get("location"), `https://${host}/x`, "redirect location");
    });
    await ctx.step("a redeploy loses no request", async () => {
      const s = sampler(url, { rate: 5, insecure: pyo.insecureTls });
      await Bun.sleep(5000);
      await redeploy(ctx, project!.services.web);
      // Old replicas drain after the new one is ready.
      await Bun.sleep(30_000);
      const out = await s.stop();
      ctx.log(`${out.sent} requests during the redeploy, ${out.failed} failed`);
      for (const f of out.failures.slice(0, 5)) ctx.log(`  at ${(f.atMs / 1000).toFixed(1)}s: ${f.why}`);
      check(out.sent > 50, `Only ${out.sent} requests were sent.`);
      atMost(out.failed, 0, `failed requests of ${out.sent}`);
    });
  },
} satisfies Test;
