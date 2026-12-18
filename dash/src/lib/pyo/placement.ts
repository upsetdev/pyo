// Where a service runs: any server of its cluster, or only the servers
// picked and every server with a tag picked (tagged now or later). Mirrors
// the API's crates/pyo-api/src/placement.rs, which refuses the same.
import type { ClusterServer } from "./types";

export type Placement = { servers: string[]; tags: string[] };

/** A service's placement. Services saved before kept `servers` and `serverTags`. */
export function placementOf(app: {
  placement?: Partial<Placement> | null;
  servers?: string[];
  serverTags?: string[];
}): Placement {
  if (app.placement !== undefined)
    return {
      servers: app.placement?.servers ?? [],
      tags: app.placement?.tags ?? [],
    };
  return {
    servers: (app.servers ?? []).filter(Boolean),
    tags: app.serverTags ?? [],
  };
}

export const isAny = (p: Placement) => !p.servers.length && !p.tags.length;

/** This server is picked, by name or by a tag it has. */
export function picks(p: Placement, n: Pick<ClusterServer, "name" | "tags">) {
  return (
    p.servers.includes(n.name) || p.tags.some((t) => (n.tags ?? []).includes(t))
  );
}

/** It may run on this server. */
export function takes(p: Placement, n: Pick<ClusterServer, "name" | "tags">) {
  return isAny(p) || picks(p, n);
}

export const samePlacement = (a: Placement, b: Placement) =>
  [...a.servers].sort().join() === [...b.servers].sort().join() &&
  [...a.tags].sort().join() === [...b.tags].sort().join();

/** What one replica needs. */
export type Need = { gpu: boolean; cpu: number; memoryGi: number };

/**
 * Why no server picked can run it, or null when one can. Any server is
 * never refused: its volume keeps it on its server, and a GPU service goes
 * to GPU servers by itself.
 */
export function placementProblem(
  p: Placement,
  servers: ClusterServer[],
  volume: { name: string; server: string } | null,
  need: Need,
  /** What its replicas ask for now on each server, given back when they move. */
  own: Record<string, { cpu: number; memoryGi: number }> = {},
): string | null {
  if (isAny(p)) return null;
  const missing = p.servers.find((n) => !servers.some((s) => s.name === n));
  if (missing) return `${missing} isn't a server of this cluster.`;
  const picked = servers.filter((s) => takes(p, s));
  if (!picked.length) return "Pick at least one server.";
  if (volume && !picked.some((s) => s.name === volume.server))
    return `Its volume lives on ${volume.server}, so it has to run there.`;
  let usable = picked.filter((s) => !s.builder);
  if (!usable.length) return "These servers only run builds.";
  if (need.gpu) {
    usable = usable.filter((s) => s.gpuDetected);
    if (!usable.length) return "It asks for a GPU. Pick a GPU server.";
  } else {
    usable = usable.filter((s) => !s.gpuDedicated);
    if (!usable.length) return "These servers only run services that use a GPU.";
  }
  // Room: only when every one of them has said what it has.
  if (usable.some((s) => !s.allocatable || s.allocatable.cpu <= 0)) return null;
  const fits = usable.some((s) => {
    const a = s.allocatable!;
    const o = own[s.name] ?? { cpu: 0, memoryGi: 0 };
    const cpu = a.cpu - (s.requested?.cpu ?? 0) + o.cpu;
    const mem = a.memoryGi - (s.requested?.memoryGi ?? 0) + o.memoryGi;
    return need.cpu <= cpu + 0.01 && need.memoryGi <= mem + 0.01;
  });
  return fits ? null : "None of these servers has room for it.";
}

// ── Databases ──────────────────────────────────────────────────────────────
// A database's instances follow the same rule, and like a service it can
// be pinned to a place (a region) instead. Instances already running stay
// where they are when the rule or a server's tags change: they move only
// when asked, one at a time (planMoves).

/** A placement, or a place its servers are in ("Frankfurt, DE"). */
export type Rule = Placement & { location?: string | null };

type Placeable = Pick<ClusterServer, "name" | "tags" | "location">;

/** Any server of its cluster will do. */
export const anywhere = (r: Rule) => isAny(r) && !r.location;

/** It may run on this server: in its place, and picked (or no servers or tags picked). */
export const ruleTakes = (r: Rule, n: Placeable) => (!r.location || n.location === r.location) && takes(r, n);

/** The servers of a cluster a rule picks (anywhere: all of them), leaving ones aside. */
export function matching<S extends Placeable & Pick<ClusterServer, "clusterId" | "removal">>(
  r: Rule,
  servers: S[],
  clusterId: string,
): S[] {
  return servers.filter((n) => n.clusterId === clusterId && !n.removal && ruleTakes(r, n));
}

/** A server a database instance can start on now. */
export const runsDatabases = (n: ClusterServer) =>
  n.status === "ready" && n.schedulable && !n.maintenance && !n.builder && !n.gpuDedicated;

/** The instance on this server is where the placement wants it. An unknown server never is (unless any server will do). */
export function onMatching(r: Rule, servers: ClusterServer[], clusterId: string, server: string) {
  if (anywhere(r)) return true;
  const n = servers.find((x) => x.clusterId === clusterId && x.name === server);
  return !!n && !n.removal && ruleTakes(r, n);
}

const list = (xs: string[]) =>
  xs.length < 2 ? (xs[0] ?? "") : `${xs.slice(0, -1).join(", ")} and ${xs[xs.length - 1]}`;

/** "Any server", "Servers in Frankfurt, DE", "Servers tagged db", "fra-2 and nyc-2", in words. */
export function placementLabel(p: Rule, inSentence = false): string {
  const label = anywhere(p)
    ? "Any server"
    : isAny(p)
      ? `Servers in ${p.location}`
      : !p.servers.length
        ? `Servers tagged ${p.tags.join(" or ")}`
        : p.tags.length
          ? `${list(p.servers)} and servers tagged ${p.tags.join(" or ")}`
          : list(p.servers);
  return inSentence && !p.servers.length ? label.charAt(0).toLowerCase() + label.slice(1) : label;
}

export type PlannedMove = {
  member: string;
  role: "primary" | "replica" | "read";
  from: string;
  to: string;
};

/**
 * The moves that put every instance on a server the placement picks: one
 * at a time, read replicas and replicas first, the primary last. Each goes
 * to the picked server with the fewest of its instances, so they spread.
 * Instances already on a picked server stay.
 */
export function planMoves(
  members: { name: string; role: "primary" | "replica" | "read"; server: string }[],
  p: Rule,
  servers: ClusterServer[],
  clusterId: string,
): PlannedMove[] {
  const targets = matching(p, servers, clusterId).filter(runsDatabases);
  if (!targets.length) return [];
  const count = new Map(targets.map((n) => [n.name, 0]));
  const moving = members.filter((m) => !onMatching(p, servers, clusterId, m.server));
  for (const m of members) if (!moving.includes(m) && count.has(m.server)) count.set(m.server, (count.get(m.server) ?? 0) + 1);
  const order = { read: 0, replica: 1, primary: 2 };
  return [...moving]
    .sort((a, b) => order[a.role] - order[b.role])
    .map((m) => {
      const to = targets.reduce((best, n) => ((count.get(n.name) ?? 0) < (count.get(best.name) ?? 0) ? n : best)).name;
      count.set(to, (count.get(to) ?? 0) + 1);
      return { member: m.name, role: m.role, from: m.server, to };
    });
}
