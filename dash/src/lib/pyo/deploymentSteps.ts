// A deployment's rollout as the steps a person thinks in: Build, Deploy and
// Health check. Each has its state, its times and its own log lines, so the
// deployment page can show where the rollout is and what that step said.
import type { Deployment, DeploymentStage, LogEntry } from "./types";

/** The stages, as steps. Queued belongs to whichever step comes first. */
const PHASES: { label: string; stages: DeploymentStage[] }[] = [
  { label: "Build", stages: ["building", "pushing"] },
  {
    label: "Deploy",
    stages: ["waiting_database", "applying", "scheduling", "pulling", "starting"],
  },
  { label: "Health check", stages: ["waiting_ready"] },
];

/** Who writes the build's lines: the builder and the tools it runs. */
const BUILD_SOURCES = new Set(["builder", "build", "buildkit", "railpack", "pack", "git", "registry"]);

export type StepState = "waiting" | "running" | "done" | "failed" | "stopped";

export type DeploymentStep = {
  label: string;
  state: StepState;
  /** The stage it's at, while it runs. */
  stage?: DeploymentStage;
  startedAt?: number;
  finishedAt?: number;
  logs: LogEntry[];
};

type Parts = Pick<Deployment, "status" | "stages" | "logs" | "failure" | "finishedAt">;

/** The deployment's steps, in order. None for a record with no stages. */
export function deploymentSteps(d: Parts): DeploymentStep[] {
  const phases = PHASES.filter((p) => p.stages.some((st) => d.stages.some((x) => x.stage === st)));
  if (!phases.length) return [];
  /** The step a stage belongs to. -1: none of its own (rolling back). */
  const stepOf = (stage: string) =>
    stage === "queued" ? 0 : phases.findIndex((p) => p.stages.includes(stage as DeploymentStage));

  const over = d.status === "succeeded" || d.status === "failed" || d.status === "cancelled";
  const running = over || d.status === "rolling_back" ? -1 : stepOf(d.status);
  // Where it went wrong: the failure's stage, or the last step that started.
  const lastStarted = phases.reduce(
    (at, p, i) => (d.stages.some((x) => p.stages.includes(x.stage) && x.startedAt) ? i : at),
    0,
  );
  const failedAt = d.failure ? stepOf(d.failure.stage) : -1;
  const broke =
    d.status === "failed" || d.status === "rolling_back"
      ? failedAt !== -1
        ? failedAt
        : lastStarted
      : -1;

  const steps: DeploymentStep[] = phases.map((p, i) => {
    const recs = d.stages.filter((x) => p.stages.includes(x.stage) || (i === 0 && x.stage === "queued"));
    const starts = recs.flatMap((x) => (x.startedAt ? [x.startedAt] : []));
    const ends = recs.flatMap((x) => (x.finishedAt ? [x.finishedAt] : []));
    const started = starts.length > 0;
    const state: StepState =
      i === broke
        ? "failed"
        : i === running
          ? "running"
          : d.status === "succeeded" || running > i || broke > i
            ? "done"
            : d.status === "cancelled" && i < lastStarted
              ? "done"
              : d.status === "cancelled" && i === lastStarted && started
                ? "stopped"
                : "waiting";
    return {
      label: p.label,
      state,
      stage: state === "running" ? (d.status as DeploymentStage) : undefined,
      startedAt: started ? Math.min(...starts) : undefined,
      finishedAt:
        state === "running" || state === "waiting"
          ? undefined
          : ends.length
            ? Math.max(...ends)
            : started
              ? d.finishedAt
              : undefined,
      logs: [],
    };
  });

  // Each line goes to its step: the build's by who wrote them, the rest by
  // the stage that had started when they were written. Machines' clocks can
  // differ by a little, so the build's own lines never count on the time.
  const build = phases.findIndex((p) => p.label === "Build");
  const timeline = d.stages
    .filter((x) => x.startedAt)
    .map((x, order) => ({ at: x.startedAt as number, order, step: stepOf(x.stage) }))
    .sort((a, b) => a.at - b.at || a.order - b.order);
  for (const line of d.logs) {
    let at = 0;
    for (const t of timeline) {
      if (t.at > line.at) break;
      if (t.step !== -1) at = t.step;
    }
    if (build !== -1 && BUILD_SOURCES.has(line.source)) at = build;
    steps[at].logs.push(line);
  }
  return steps;
}
