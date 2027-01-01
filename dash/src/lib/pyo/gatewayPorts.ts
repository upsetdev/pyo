import type { Application } from "./types";

// Public TCP and UDP ports through the gateway: the ones it counts
// connections on.

/** A service's public ports that go through the gateway. */
export const gatewayPorts = (app: Pick<Application, "ports" | "workloadKind">) =>
  app.workloadKind === "CronJob"
    ? []
    : app.ports.filter((p) => p.exposure === "loadbalancer" && p.proxy !== false);

/** Why HTTP/3 can't go on: a service there has its UDP port in the gateway. */
export function http3PortHeld(
  services: Pick<Application, "name" | "clusterId" | "ports" | "workloadKind">[],
  clusterId: string,
): string | null {
  for (const a of services.filter((a) => a.clusterId === clusterId)) {
    const p = gatewayPorts(a).find(
      (p) => p.protocol === "UDP" && [443, 10443].includes(p.publicPort ?? p.containerPort),
    );
    if (p)
      return `${a.name} uses UDP port ${p.publicPort ?? p.containerPort} through the gateway. Give it another public port and deploy it first.`;
  }
  return null;
}

/** "5353/UDP" */
export const portLabel = (port: number, protocol: string) =>
  `${port}/${protocol === "UDP" ? "UDP" : "TCP"}`;

/**
 * Where a service's "View analytics" goes on the Analytics page: its ports
 * when they're all it serves, else its project's traffic, and its website's
 * when it has exactly one.
 */
export function serviceAnalytics(
  app: Pick<Application, "id" | "projectId" | "domains" | "ports" | "workloadKind"> | undefined,
) {
  const domains = app?.domains.filter((d) => d.status === "active") ?? [];
  if (app && !domains.length && gatewayPorts(app).length)
    return { view: "ports" as const, service: app.id };
  return {
    project: app?.projectId,
    site: domains.length === 1 ? domains[0].id : undefined,
  };
}
