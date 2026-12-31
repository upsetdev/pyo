// Which ports the gateway counts, and where a service's "View analytics" goes.
// bun test dash/scripts/gateway-ports.test.ts
import { expect, test } from "bun:test";
import { gatewayPorts, portLabel, serviceAnalytics } from "../src/lib/pyo/gatewayPorts";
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
