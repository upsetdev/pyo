// A service's outbound server: its internet traffic leaves from a chosen
// server of its cluster, or from the backup while that one can't be reached.
import { publicIpsOf } from "~/components/pyo/Addresses";
import type { Tone } from "~/components/ui/Badge";
import type { Application, Cluster, ClusterServer, Outbound, OutboundCapability, OutboundState } from "./types";

/** Why the cluster can't do it, or null. "agent" is also an install that's updating or needs its refresh command. */
export function outboundBlock(c: OutboundCapability, install?: Cluster["capabilities"]["agentInstall"]): string | null {
  if (c.available) return null;
  if (c.reason === "agent") {
    if (install?.state === "updating") return "This cluster is updating. Try again when its update finishes.";
    if (install?.state === "outdated" || install?.state === "roles")
      return "Run the command under Refresh this cluster in the cluster's settings first.";
    return "Update this cluster's agent first.";
  }
  if (c.reason === "network") return "Only works with k3s's default pod network.";
  if (c.reason === "servers") return "Needs 2 or more servers.";
  return "Not available on this cluster.";
}

/** The servers to choose from: all but build-only ones and ones being removed. */
export const outboundServers = (servers: ClusterServer[], clusterId: string) =>
  servers.filter((n) => n.clusterId === clusterId && !n.removal && !n.builder);

export const sameOutbound = (a: Outbound | null, b: Outbound | null) =>
  a?.server === b?.server && a?.backup === b?.backup;

/** The addresses to allow at the other end: the server's and the backup's. */
export const outboundIps = (o: Outbound | null, servers: ClusterServer[]) =>
  [o?.server, o?.backup]
    .filter((name): name is string => !!name)
    .map((name) => {
      const n = servers.find((x) => x.name === name);
      return { server: name, ip: n && publicIpsOf(n).v4 };
    });

export const OUTBOUND_STATE: Record<OutboundState["state"], { tone: Tone; label: string }> = {
  starting: { tone: "progress", label: "Starting" },
  active: { tone: "success", label: "Active" },
  backup: { tone: "warning", label: "Using the backup" },
  blocked: { tone: "danger", label: "Blocked" },
};

/** The state to show, or null while nothing runs: a stopped service, or a cron job between runs. */
export function outboundShown(
  app: Pick<Application, "status" | "workloadKind" | "outbound" | "outboundState">,
): OutboundState["state"] | null {
  const state = app.outbound && app.outboundState?.state;
  if (!state || app.status === "stopped") return null;
  // The API's word for no replica reporting too.
  if (state === "starting" && (app.workloadKind === "CronJob" || !["running", "deploying", "degraded"].includes(app.status)))
    return null;
  return state;
}

/** What's wrong, for the states that need words. */
export function outboundProblem(o: Outbound, state: OutboundState["state"]): string | null {
  if (state === "backup") return `${o.server} can't be reached.`;
  if (state !== "blocked") return null;
  return o.backup
    ? `${o.server} and ${o.backup} can't be reached. Outbound traffic is stopped.`
    : `${o.server} can't be reached. Outbound traffic is stopped.`;
}

/** What a save does to a running service, to confirm first. Null: nothing it would notice. */
export function outboundEffect(
  app: Pick<Application, "status" | "currentDeploymentId" | "workloadKind" | "outbound" | "outboundState">,
  next: Outbound | null,
  hasVolume: boolean,
): string | null {
  if (!app.currentDeploymentId || app.status === "stopped") return null;
  const saved = app.outbound ?? null;
  if (!saved !== !next) {
    // A cron job's next run has it.
    if (app.workloadKind === "CronJob") return null;
    return hasVolume ? "The service restarts." : "Its replicas are replaced one at a time.";
  }
  const moves =
    saved?.server !== next?.server ||
    (app.outboundState?.state === "backup" && saved?.backup !== next?.backup);
  return moves ? "Open outbound connections are cut." : null;
}

/** The services that use a server for their outbound traffic, as server or backup. */
export const outboundUsers = <A extends Pick<Application, "clusterId" | "outbound">>(
  services: A[],
  n: Pick<ClusterServer, "clusterId" | "name">,
) =>
  services.filter(
    (a) => a.clusterId === n.clusterId && (a.outbound?.server === n.name || a.outbound?.backup === n.name),
  );
