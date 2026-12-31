import type { Application } from "./types";

// Public TCP and UDP ports through the gateway: the ones it counts
// connections on.

/** A service's public ports that go through the gateway. */
export const gatewayPorts = (app: Pick<Application, "ports" | "workloadKind">) =>
  app.workloadKind === "CronJob"
    ? []
    : app.ports.filter((p) => p.exposure === "loadbalancer" && p.proxy !== false);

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
