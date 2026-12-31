// A service's outbound server: what the Networking page says and offers,
// and which services keep a server from being removed.
// bun test dash/scripts/outbound.test.ts
import { expect, test } from "bun:test";
import {
  outboundBlock,
  outboundEffect,
  outboundIps,
  outboundProblem,
  outboundServers,
  outboundUsers,
  sameOutbound,
} from "../src/lib/pyo/outbound";
import type { Application, ClusterServer } from "../src/lib/pyo/types";

const server = (name: string, more: Partial<ClusterServer> = {}) =>
  ({ id: name, clusterId: "cl_1", name, status: "ready", internalIP: "10.0.0.1", ...more }) as ClusterServer;
const app = (more: Partial<Application> = {}) =>
  ({
    clusterId: "cl_1",
    status: "running",
    workloadKind: "Deployment",
    currentDeploymentId: "dpl_1",
    outbound: null,
    outboundState: null,
    ...more,
  }) as Application;

test("each reason a cluster can't do it has its words", () => {
  expect(outboundBlock({ available: true, reason: null })).toBeNull();
  expect(outboundBlock({ available: false, reason: "agent" })).toBe("Update this cluster's agent first.");
  expect(outboundBlock({ available: false, reason: "network" })).toBe("Only works with k3s's default pod network.");
  expect(outboundBlock({ available: false, reason: "servers" })).toBe("Needs 2 or more servers.");
  expect(outboundBlock({ available: false, reason: null })).toBe("Not available on this cluster.");
});

test("offers the cluster's servers, not build-only ones or ones being removed", () => {
  const list = [
    server("server-1"),
    server("server-2", { status: "not_ready" }),
    server("build-1", { builder: true }),
    server("old-1", { removal: { state: "draining", force: false } }),
    server("other-1", { clusterId: "cl_2" }),
  ];
  expect(outboundServers(list, "cl_1").map((n) => n.name)).toEqual(["server-1", "server-2"]);
});

test("the IPs to allow are the server's and the backup's public IPv4", () => {
  const list = [
    server("server-1", { publicIpv4: "203.0.113.10", publicIpv6: "2001:db8::1" }),
    server("server-2", { publicIpv4: "203.0.113.20" }),
    server("server-3"),
  ];
  expect(outboundIps(null, list)).toEqual([]);
  expect(outboundIps({ server: "server-1" }, list)).toEqual([{ server: "server-1", ip: "203.0.113.10" }]);
  expect(outboundIps({ server: "server-2", backup: "server-3" }, list)).toEqual([
    { server: "server-2", ip: "203.0.113.20" },
    { server: "server-3", ip: undefined },
  ]);
});

test("says what's wrong only when something is", () => {
  const o = { server: "server-1", backup: "server-2" };
  expect(outboundProblem(o, "starting")).toBeNull();
  expect(outboundProblem(o, "active")).toBeNull();
  expect(outboundProblem(o, "backup")).toBe("server-1 can't be reached.");
  expect(outboundProblem(o, "blocked")).toBe(
    "server-1 and server-2 can't be reached. Outbound traffic is stopped.",
  );
  expect(outboundProblem({ server: "server-1" }, "blocked")).toBe(
    "server-1 can't be reached. Outbound traffic is stopped.",
  );
});

test("confirms what a running service would notice", () => {
  const on = { server: "server-1" };
  const replaced = "Its replicas are replaced one at a time.";
  const cut = "Open outbound connections are cut.";
  expect(outboundEffect(app(), on, false)).toBe(replaced);
  expect(outboundEffect(app({ outbound: on }), null, false)).toBe(replaced);
  expect(outboundEffect(app(), on, true)).toBe("The service restarts.");
  expect(outboundEffect(app({ outbound: on }), { server: "server-2" }, false)).toBe(cut);
  // Only the backup: cut only while it's the one in use.
  const both = { server: "server-1", backup: "server-2" };
  expect(outboundEffect(app({ outbound: on }), both, false)).toBeNull();
  expect(
    outboundEffect(app({ outbound: both, outboundState: { state: "backup", server: "server-2" } }), on, false),
  ).toBe(cut);
  // Nothing runs, or the next run has it.
  expect(outboundEffect(app({ status: "stopped" }), on, false)).toBeNull();
  expect(outboundEffect(app({ currentDeploymentId: undefined }), on, false)).toBeNull();
  expect(outboundEffect(app({ workloadKind: "CronJob" }), on, false)).toBeNull();
});

test("the same servers are no change", () => {
  expect(sameOutbound(null, null)).toBe(true);
  expect(sameOutbound({ server: "server-1" }, { server: "server-1", backup: undefined })).toBe(true);
  expect(sameOutbound(null, { server: "server-1" })).toBe(false);
  expect(sameOutbound({ server: "server-1", backup: "server-2" }, { server: "server-1" })).toBe(false);
});

test("a server in use, as server or backup, on its own cluster", () => {
  const list = [
    app({ name: "api", outbound: { server: "server-1" } }),
    app({ name: "web", outbound: { server: "server-2", backup: "server-1" } }),
    app({ name: "docs" }),
    app({ name: "other", clusterId: "cl_2", outbound: { server: "server-1" } }),
  ];
  expect(outboundUsers(list, server("server-1")).map((a) => a.name)).toEqual(["api", "web"]);
  expect(outboundUsers(list, server("server-3"))).toEqual([]);
});
