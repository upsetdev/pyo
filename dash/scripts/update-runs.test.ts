// The update dialog and past updates in Settings › Updates.
// bun test dash/scripts/update-runs.test.ts
import { expect, test } from "bun:test";
import { dialogView, notUpdated } from "../src/lib/pyo/updateRuns";
import type { UpdateRun, Updates } from "../src/lib/pyo/types";

const run = (r: Partial<UpdateRun> = {}): UpdateRun => ({
  id: "upd_1",
  version: "0.2.0",
  fromVersion: "0.1.0",
  trigger: "manual",
  status: "succeeded",
  startedBy: null,
  agents: [],
  message: null,
  createdAt: 1,
  updatedAt: 2,
  finishedAt: 2,
  ...r,
});
const updates = (history: UpdateRun[], available = false) =>
  ({ active: history.find((r) => !r.finishedAt) ?? null, history, available }) as Updates;

test("the dialog says how the update it was open for ended", () => {
  const running = run({ status: "agents", finishedAt: null });
  expect(dialogView(updates([running], true), "upd_1")).toEqual({ ended: undefined, form: false });
  expect(dialogView(updates([run()]), "upd_1")).toEqual({ ended: run(), form: false });
  // Another release came out meanwhile: this one is still done.
  expect(dialogView(updates([run()], true), "upd_1").form).toBe(false);
});

test("an update that didn't finish can be started again, when something can be updated", () => {
  const partial = run({ status: "partial" });
  expect(dialogView(updates([partial], true), "upd_1")).toEqual({ ended: partial, form: true });
  expect(dialogView(updates([partial]), "upd_1")).toEqual({ ended: partial, form: false });
});

test("opened for a new update, it says nothing of an earlier one", () => {
  expect(dialogView(updates([run()], true), null)).toEqual({ ended: undefined, form: true });
});

test("each agent left behind comes with its reason", () => {
  const agents: UpdateRun["agents"] = [
    { clusterId: "c1", name: "one", state: "done" },
    { clusterId: "c2", name: "two", state: "skipped", message: "Not reachable." },
    { clusterId: "c3", name: "three", state: "failed" },
  ];
  expect(notUpdated(run({ status: "partial", agents })).map((a) => [a.name, a.why])).toEqual([
    ["two", "Not reachable."],
    ["three", "The agent gave no reason. Check that its server is online, then update again."],
  ]);
  expect(notUpdated(run({ agents }))).toEqual([]);
});
