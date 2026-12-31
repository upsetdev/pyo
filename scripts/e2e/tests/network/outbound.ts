// A service's outbound server, as an outside machine sees it: which
// server's address its requests come from. In a cluster of three servers,
// it runs on the shared Pyo's machine and leaves from there, then from
// the second server, from the third while the second is down, and from its
// own again when it's off. A request every 200 ms, so one that leaves from
// the wrong server for a moment shows up too.
//
// The two servers join as plain k3s agents with the cluster's token, so
// no Tailscale is needed. The outside machine has to have a public
// address: a private one is reached directly, with or without it.

import { check, equal } from "../../lib/expect";
import { deployCompose, waitDeployed } from "../../lib/deploy";
import { addSecret } from "../../lib/secrets";
import type { Machine, Test } from "../../lib/types";
import { waitFor } from "../../lib/wait";

const IMAGE = "docker.io/library/busybox:1.37";
const PORT = 8089;

// Answers any request, and keeps "<seconds> <address>" of each.
const OUTSIDE = `
import http.server, time
log = open("/root/outbound.log", "a", buffering=1)
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        log.write(f"{time.time():.2f} {self.client_address[0]}\\n")
        self.send_response(204)
        self.end_headers()
    def log_message(self, *a): pass
http.server.ThreadingHTTPServer(("0.0.0.0", ${PORT}), H).serve_forever()
`;

export default {
  name: "A service's outbound traffic leaves from the chosen server",
  needs: { pyo: true, machines: 3, publicMachines: true, features: ["outbound-server"] },
  tags: ["network", "outbound"],
  timeoutMs: 60 * 60_000,
  async run(ctx) {
    const pyo = ctx.pyo;
    const [chosen, backup, outside] = ctx.machines;
    const own = pyo.machine;
    const servers = async () => ((await pyo.api.state()).servers ?? []).filter((s: any) => s.clusterId === pyo.clusterId);

    await ctx.step("two more servers join", async () => {
      const token = (await own.exec("cat /var/lib/rancher/k3s/server/node-token")).stdout.trim();
      addSecret(token);
      const version = (await own.exec("k3s --version | head -1 | cut -d' ' -f3")).stdout.trim();
      check(version.startsWith("v"), `k3s --version said "${version}"`);
      for (const m of [chosen, backup]) {
        ctx.cleanup(`remove ${m.name} from the cluster`, async () => {
          const s = (await servers()).find((s: any) => s.name === m.name);
          if (s) await pyo.api.op({ op: "removeServer", serverId: s.id, force: true });
        });
        // TODO(unverified): the machines reach each other's UDP 8472 and
        // the first one's TCP 6443 on their public addresses.
        await m.exec(
          `export K3S_URL='https://${own.address}:6443' K3S_TOKEN='${token}' INSTALL_K3S_VERSION='${version}'\ncurl -sfL https://get.k3s.io | sh -s - agent --node-name '${m.name}'`,
          { timeoutMs: 10 * 60_000 },
        );
      }
      await waitFor("both are ready", async () => (await servers()).filter((s: any) => s.status === "ready").length >= 3, {
        timeoutMs: 10 * 60_000,
        log: ctx.log,
      });
    });

    await outside.exec(
      `cat > /root/outside.py <<'PY'\n${OUTSIDE}\nPY\nrm -f /root/outbound.log\nsystemd-run --unit=pyo-e2e-outside python3 /root/outside.py`,
    );
    /** The addresses the last requests came from, over some seconds. */
    const seen = async (seconds: number) => {
      const r = await outside.exec(
        `sleep ${seconds}; awk -v from="$(( $(date +%s) - ${seconds} ))" '$1 > from { print $2 }' /root/outbound.log | sort -u`,
      );
      return r.stdout.trim().split("\n").filter(Boolean);
    };
    const comesFrom = (m: Machine, timeoutMs = 3 * 60_000) =>
      waitFor(`every request comes from ${m.name}`, async () => {
        const s = await seen(5);
        if (s.length !== 1 || s[0] !== m.address) throw new Error(`from ${s.join(", ") || "nobody"}`);
        return true;
      }, { timeoutMs, everyMs: 1000, log: ctx.log });

    const name = ctx.name("outbound");
    const project = await ctx.step("a service on the first server", async () => {
      const p = await deployCompose(
        ctx,
        name,
        `services:\n  caller:\n    image: ${IMAGE}\n    command: ["sh", "-c", "while :; do wget -q -T 2 -O /dev/null http://${outside.address}:${PORT}/; usleep 200000; done"]\n    healthcheck:\n      disable: true\n    x-pyo:\n      placement: { servers: [${(await servers()).find((s: any) => s.name !== chosen.name && s.name !== backup.name).name}] }\n`,
      );
      await waitDeployed(ctx, p);
      return p;
    });
    const serviceId = project!.services.caller;
    const set = (outbound: unknown) => pyo.api.op({ op: "setServiceOutbound", serviceId, outbound });
    // A server that's down answers for Pyo's address too, until Kubernetes
    // takes it out: a call sent there hangs, so each gets 10 seconds.
    const late = () => Bun.sleep(10_000).then(() => Promise.reject(new Error("Pyo didn't answer in 10 seconds")));
    const state = async () => (await Promise.race([pyo.api.state(), late()])).services.find((s: any) => s.id === serviceId)?.outboundState;
    await ctx.step("it leaves from its own server", () => comesFrom(own));

    await ctx.step("on: from the chosen server", async () => {
      await set({ server: chosen.name, backup: backup.name });
      await comesFrom(chosen, 5 * 60_000);
      await waitFor("Pyo says so", async () => (await state())?.state === "active", { timeoutMs: 60_000 });
      equal((await state()).server, chosen.name, "the server in use");
    });

    await ctx.step("the chosen server can't be removed", async () => {
      const s = (await servers()).find((s: any) => s.name === chosen.name);
      const refused = await pyo.api.op({ op: "removeServer", serverId: s.id, force: true }).then(() => null, (e: Error) => e.message);
      check(refused?.includes("caller"), `removeServer: ${refused ?? "it was removed"}`);
    });

    await ctx.step("the chosen server is down: from the backup, never from its own", async () => {
      const from = Number((await outside.exec("date +%s")).stdout);
      await chosen.exec("systemctl stop k3s-agent; ip link set flannel.1 down");
      ctx.cleanup("start the chosen server again", () => chosen.exec("systemctl start k3s-agent", { check: false }));
      await comesFrom(backup);
      const all = await outside.exec(`awk '$1 > ${from} { print $2 }' /root/outbound.log | sort -u`);
      check(!all.stdout.includes(own.address), `A request came from its own server: ${all.stdout.trim()}`);
      await waitFor("Pyo says so", async () => (await state())?.state === "backup", { timeoutMs: 2 * 60_000 });
    });

    await ctx.step("both are down: nothing leaves", async () => {
      await backup.exec("systemctl stop k3s-agent; ip link set flannel.1 down");
      await waitFor("Pyo says it's stopped", async () => (await state())?.state === "blocked", { timeoutMs: 2 * 60_000 });
      equal((await seen(10)).length, 0, "addresses that sent a request");
    });

    await ctx.step("the chosen server is back", async () => {
      await backup.exec("systemctl start k3s-agent");
      await chosen.exec("systemctl start k3s-agent");
      await comesFrom(chosen, 5 * 60_000);
    });

    await ctx.step("off: from its own server", async () => {
      await set(null);
      await comesFrom(own, 5 * 60_000);
      equal(await state(), null, "outboundState");
      await waitFor(
        "nothing is left on the server",
        async () => (await own.exec("ip rule | grep -c '^5200:' || true")).stdout.trim() === "0",
        { timeoutMs: 5 * 60_000, log: ctx.log },
      );
    });
  },
} satisfies Test;
