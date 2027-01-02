// What the Updates page shows of a run of Pyo's update.
import type { UpdateRun, Updates } from "./types";

/**
 * The run the dialog was open for (`watched`) once it ended, and whether
 * there's an update to start in it: not while one runs, nor after one that
 * left nothing to do from here.
 */
export function dialogView(u: Updates, watched: string | null) {
  const ended = u.active
    ? undefined
    : u.history.find((r) => r.id === watched && r.finishedAt);
  const form = !u.active && !(ended && (ended.status === "succeeded" || !u.available));
  return { ended, form };
}

/** The agents a run left on their old version, each with its reason. */
export function notUpdated(run: UpdateRun) {
  if (run.status === "succeeded") return [];
  return run.agents
    .filter((a) => a.state === "failed" || a.state === "skipped")
    .map((a) => ({
      clusterId: a.clusterId,
      name: a.name,
      why:
        a.message ||
        "The agent gave no reason. Check that its server is online, then update again.",
    }));
}
