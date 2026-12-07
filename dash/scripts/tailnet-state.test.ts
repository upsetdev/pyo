// Which clusters the Tailscale card shows as on another tailnet.
// bun test scripts/tailnet-state.test.ts
import { expect, test } from "bun:test";
import { onAnotherTailnet, otherTailnet } from "../src/lib/pyo/tailnetState";
import type { TeamTailscale } from "../src/lib/pyo/types";

type Row = TeamTailscale["clusters"][number];
const row = (r: Partial<Row>): Row => ({ id: "cl_1", state: "member", suffix: null, servers: 0, onTailnet: 0, ...r });
const TEAM = "tail2.ts.net";

test("a cluster with its own client elsewhere", () => {
  const r = row({ state: "elsewhere", suffix: "tail1.ts.net", servers: 1 });
  expect(onAnotherTailnet(r)).toBe(true);
  expect(otherTailnet(r, TEAM)).toBe("tail1.ts.net");
});

test("a server that was on Tailscale before it connected", () => {
  // Joined to a tailnet, none of them the team's.
  const r = row({ servers: 1, onTailnet: 0, suffix: TEAM });
  expect(onAnotherTailnet(r)).toBe(true);
  // The name comes from the agent's report, with or without the last dot.
  expect(otherTailnet(r, TEAM, "tail1.ts.net.")).toBe("tail1.ts.net");
  // Not known yet, or the same as the team's: no name to show.
  expect(otherTailnet(r, TEAM, null)).toBeNull();
  expect(otherTailnet(r, TEAM, TEAM)).toBeNull();
});

test("not on any tailnet, or on the team's, is not another tailnet", () => {
  expect(onAnotherTailnet(row({ servers: 0, onTailnet: 0 }))).toBe(false);
  expect(onAnotherTailnet(row({ servers: 2, onTailnet: 2 }))).toBe(false);
  // One of two has joined: still joining, not elsewhere.
  expect(onAnotherTailnet(row({ servers: 2, onTailnet: 1 }))).toBe(false);
  expect(onAnotherTailnet(row({ state: "holder", servers: 1, onTailnet: 0 }))).toBe(false);
  expect(onAnotherTailnet(row({ state: "waiting", servers: 1, onTailnet: 0 }))).toBe(false);
  expect(otherTailnet(row({ servers: 2, onTailnet: 2 }), TEAM, "tail1.ts.net")).toBeNull();
});
