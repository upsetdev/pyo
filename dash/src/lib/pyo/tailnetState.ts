import type { TeamTailscale } from "~/lib/pyo/types";

type Row = TeamTailscale["clusters"][number];

/**
 * Which Tailscale a team's cluster uses. A cluster has one of two settings:
 *
 * - "team": its servers are on the team's tailnet, which Pyo manages. It
 *   gets tailnet domains, and new servers join by themselves.
 * - "own": its servers were on Tailscale before it connected, on another
 *   tailnet, and stayed there. Pyo never logs a server out by itself, and
 *   leaves that Tailscale as it is. No tailnet domains.
 *
 * "none" until a server of it is on any tailnet. "client": it keeps a
 * client of its own for another tailnet (set up before teams had one).
 */
export type TailscaleSetting = "team" | "own" | "client" | "none";

export function tailscaleSetting(row: Row): TailscaleSetting {
  if (row.state === "elsewhere") return "client";
  if (row.onTailnet > 0) return "team";
  if (row.state === "member" && row.servers > 0) return "own";
  return "none";
}

/** A team's cluster whose servers are on a tailnet that isn't the team's. */
export function onAnotherTailnet(row: Row): boolean {
  const x = tailscaleSetting(row);
  return x === "own" || x === "client";
}

/**
 * Moving it to the team's tailnet is offered: it uses its own Tailscale or
 * client, or it's a member with no server on a tailnet yet. Never the
 * cluster that keeps the team's client, which joins by itself.
 */
export function canMoveToTeam(row: Row): boolean {
  const x = tailscaleSetting(row);
  return x === "own" || x === "client" || (x === "none" && row.state === "member");
}

/**
 * That tailnet's name ("tail1234.ts.net"), when Pyo knows it: the
 * cluster's own client's, else what the cluster's agent reports.
 */
export function otherTailnet(row: Row, team: string | null, reported?: string | null): string | null {
  if (!onAnotherTailnet(row)) return null;
  if (row.state === "elsewhere") return row.suffix && row.suffix !== team ? row.suffix : null;
  const name = reported?.replace(/\.$/, "") ?? "";
  return name && name !== team ? name : null;
}
