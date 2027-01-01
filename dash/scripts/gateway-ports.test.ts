// Which ports the gateway counts, and where a service's "View analytics" goes.
// bun test dash/scripts/gateway-ports.test.ts
import { expect, test } from "bun:test";
import { publicPortError, type DraftPort } from "../src/lib/pyo/draft";
import { gatewayPorts, http3PortHeld, portLabel, serviceAnalytics } from "../src/lib/pyo/gatewayPorts";
import type { Application } from "../src/lib/pyo/types";

const port = (exposure: string, more = {}) => ({ id: "p", name: "p", containerPort: 5353, protocol: "UDP", exposure, ...more });
const domain = (id: string, status: string) => ({ id, status });
const app = (ports: object[], domains: object[] = [], workloadKind = "Deployment") =>
  ({ id: "svc_1", projectId: "prj_1", ports, domains, workloadKind }) as unknown as Application;

test("only public ports through the gateway count", () => {
  expect(gatewayPorts(app([port("loadbalancer")]))).toHaveLength(1);
  expect(gatewayPorts(app([port("loadbalancer", { proxy: true })]))).toHaveLength(1);
  expect(gatewayPorts(app([port("loadbalancer", { proxy: false })]))).toHaveLength(0);
  expect(gatewayPorts(app([port("nodeport"), port("http"), port("internal")]))).toHaveLength(0);
  expect(gatewayPorts(app([port("loadbalancer")], [], "CronJob"))).toHaveLength(0);
});

test("a port's label", () => {
  expect(portLabel(5353, "UDP")).toBe("5353/UDP");
  expect(portLabel(5432, "TCP")).toBe("5432/TCP");
});

test("a service with only ports opens its ports", () => {
  const ports = { view: "ports", service: "svc_1" } as const;
  expect(serviceAnalytics(app([port("loadbalancer")]))).toEqual(ports);
  expect(serviceAnalytics(app([port("loadbalancer")], [domain("d1", "pending")]))).toEqual(ports);
});

test("a service with a website opens its traffic", () => {
  expect(serviceAnalytics(app([port("loadbalancer")], [domain("d1", "active")]))).toEqual({ project: "prj_1", site: "d1" });
  expect(serviceAnalytics(app([], [domain("d1", "active"), domain("d2", "active")]))).toEqual({ project: "prj_1", site: undefined });
  expect(serviceAnalytics(app([port("loadbalancer", { proxy: false })]))).toEqual({ project: "prj_1", site: undefined });
  expect(serviceAnalytics(undefined)).toEqual({ project: undefined, site: undefined });
});

const pub = (publicPort: number, protocol = "TCP", more = {}) =>
  ({ id: "p", name: "p", containerPort: 9000, protocol, exposure: "loadbalancer", publicPort, ...more }) as DraftPort;

test("ports the servers and Pyo need", () => {
  for (const n of [5005, 5006, 6444, 8977, 10248, 10249, 10256, 10257, 10259]) {
    expect(publicPortError(pub(n))).toContain("Pyo and Kubernetes need this port");
    expect(publicPortError(pub(n, "UDP"))).toBeUndefined();
    expect(publicPortError(pub(n), { saved: [pub(n)] })).toBeUndefined();
    expect(publicPortError(pub(n), { saved: [pub(n, "UDP")] })).toBeDefined();
  }
});

test("port 8000 only where Pyo runs, and only a new one", () => {
  expect(publicPortError(pub(8000))).toBeUndefined();
  expect(publicPortError(pub(8000), { pyoHere: true })).toContain("Pyo itself uses this port");
  expect(publicPortError(pub(8000, "UDP"), { pyoHere: true })).toBeUndefined();
  expect(publicPortError(pub(8000, "TCP", { proxy: false }), { pyoHere: true, saved: [pub(8000)] })).toBeUndefined();
});

test("HTTP/3's port through the gateway", () => {
  for (const n of [443, 10443]) {
    expect(publicPortError(pub(n, "UDP"))).toContain("HTTP/3 uses this port");
    expect(publicPortError(pub(n, "UDP", { proxy: false }))).toBeUndefined();
    expect(publicPortError(pub(n, "UDP"), { saved: [pub(n, "UDP")] })).toBeUndefined();
    expect(publicPortError(pub(n, "UDP"), { saved: [pub(n, "UDP", { proxy: false })] })).toBeDefined();
  }
  const on = (ports: object[], clusterId = "cl_1") => [{ ...app(ports), name: "quic", clusterId }];
  expect(http3PortHeld(on([pub(443, "UDP")]), "cl_1")).toContain("quic uses UDP port 443");
  expect(http3PortHeld(on([pub(443, "UDP")]), "cl_2")).toBeNull();
  expect(http3PortHeld(on([pub(443, "UDP", { proxy: false }), pub(443)]), "cl_1")).toBeNull();
});
