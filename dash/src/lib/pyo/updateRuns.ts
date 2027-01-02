// What the update dialog shows of a run of Pyo's update.
import type { Updates } from "./types";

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
