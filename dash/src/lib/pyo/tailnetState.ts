import type { TeamTailscale } from "~/lib/pyo/types";

type Row = TeamTailscale["clusters"][number];

/**
 * A team's cluster whose servers are on a tailnet that isn't the team's.
 * Either it keeps a client of its own there ("elsewhere"), or its servers
 * were on Tailscale before it connected and stayed where they were: Pyo
 * never logs a server out by itself.
 */
export function onAnotherTailnet(row: Row): boolean {
  if (row.state === "elsewhere") return true;
  return row.state === "member" && row.servers > 0 && row.onTailnet === 0;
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
