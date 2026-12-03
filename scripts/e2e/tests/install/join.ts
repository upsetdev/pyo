// A second machine joins the shared Pyo's cluster. Pyo's join command
// needs Tailscale, so this sets up Tailscale for the team first, with an
// API access token of a throwaway tailnet (PYO_E2E_TAILSCALE_TOKEN). Never
// a tailnet people use: the machines join it, and Pyo writes its policy.
// Pyo deletes the token once the setup is done, so each run needs a new
// one. As in docs/tailscale-all-clusters.md and
// scripts/tailscale-real-e2e.sh steps 1 and 2.
//
// planTailscaleSetup and setUpTailscale are dashboard-only ops: they go
// through the admin's session on the server (lib/install.ts).
//
// At the end the server leaves the cluster (removeServer) and the team's
// Tailscale is removed (removeTailscale). The machines stay in the
// throwaway tailnet's machine list until the tailnet is deleted.

import { addSecret } from "../../lib/secrets";
import { check, equal } from "../../lib/expect";
import { failure } from "../../lib/exec";
import type { Test } from "../../lib/types";
import { waitFor } from "../../lib/wait";

export default {
  name: "A second server joins the cluster over Tailscale",
  needs: { pyo: true, machines: 1, env: ["PYO_E2E_TAILSCALE_TOKEN"] },
  tags: ["install", "tailscale"],
  timeoutMs: 45 * 60_000,
  async run(ctx) {
    const pyo = ctx.pyo;
    const second = ctx.machines[0];
    const token = ctx.env("PYO_E2E_TAILSCALE_TOKEN", { secret: true })!;
    const server = async () => (await pyo.api.state()).servers?.find((s: any) => s.clusterId === pyo.clusterId && s.name === second.name);

    await ctx.step("set up Tailscale for the team", async () => {
      ctx.cleanup("remove the team's Tailscale", () => pyo.dashboardOp({ op: "removeTailscale", teamId: pyo.teamId }));
      const plan = await pyo.dashboardOp({ op: "planTailscaleSetup", teamId: pyo.teamId, token });
      const version = plan?.plan?.version;
      check(typeof version === "string", `planTailscaleSetup gave no plan version: ${JSON.stringify(plan).slice(0, 200)}`);
      const out = await pyo.dashboardOp({ op: "setUpTailscale", teamId: pyo.teamId, token, version });
      check(out?.ok === true, `setUpTailscale: ${out?.error ?? JSON.stringify(out).slice(0, 200)}`);
    });

    const join = await ctx.step("get a join command", async () => {
      const r = await waitFor(
        "Pyo makes a join command",
        () => pyo.api.op({ op: "joinServer", clusterId: pyo.clusterId, serverName: second.name }),
        { timeoutMs: 10 * 60_000, everyMs: 15_000, log: ctx.log },
      );
      check(typeof r?.command === "string", "joinServer gave no command.");
      addSecret(r.command);
      if (r.tailnetFirst?.command) addSecret(r.tailnetFirst.command);
      return r as { command: string; tailnetFirst?: { server: string; command: string } | null };
    });

    if (join!.tailnetFirst?.command) {
      // TODO(unverified): when the control plane isn't on the tailnet yet,
      // Pyo returns a command for it first. Run there, on the shared Pyo's machine.
      await ctx.step(`put ${join!.tailnetFirst.server} on the tailnet first`, async () => {
        const r = await pyo.machine.exec(join!.tailnetFirst!.command, { check: false, timeoutMs: 15 * 60_000 });
        if (r.code !== 0) throw new Error(failure(`the tailnet command on ${pyo.machine.name}`, r));
      });
    }

    await ctx.step("run it on the second machine", async () => {
      ctx.cleanup(`remove ${second.name} from the cluster`, async () => {
        const s = await server();
        if (s) await pyo.api.op({ op: "removeServer", serverId: s.id, force: true });
      });
      const r = await second.exec(join!.command, { check: false, timeoutMs: 25 * 60_000 });
      if (r.code !== 0) throw new Error(failure(`the join command on ${second.name}`, r));
    });

    await ctx.step("the server is ready in the cluster", async () => {
      const s = await waitFor(`${second.name} is ready`, async () => ((await server())?.status === "ready" ? server() : null), {
        timeoutMs: 15 * 60_000,
        log: ctx.log,
      });
      equal(s.status, "ready", second.name);
    });
  },
} satisfies Test;
