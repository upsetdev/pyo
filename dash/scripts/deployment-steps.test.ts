// A deployment's stages and log, as the steps its page shows: Build, Deploy
// and Health check, each with its state and its own lines.
// bun test dash/scripts/deployment-steps.test.ts
import { expect, test } from "bun:test";
import { deploymentSteps } from "../src/lib/pyo/deploymentSteps";
import type { Deployment, DeploymentStage, LogEntry } from "../src/lib/pyo/types";

const GIT: DeploymentStage[] = ["queued", "building", "pushing", "applying", "scheduling", "pulling", "starting", "waiting_ready"];
const IMAGE: DeploymentStage[] = ["queued", "applying", "scheduling", "pulling", "starting", "waiting_ready"];

/** Stages 10 s apart from t=1000, started up to `reached` and finished before it. */
function staged(plan: DeploymentStage[], reached: DeploymentStage | "all") {
  const at = reached === "all" ? plan.length : plan.indexOf(reached);
  return plan.map((stage, i) => ({
    stage,
    ...(i <= at ? { startedAt: 1000 + i * 10_000 } : {}),
    ...(i < at ? { finishedAt: 1000 + (i + 1) * 10_000 } : {}),
  }));
}

const line = (at: number, source: string, message = "x"): LogEntry => ({ id: `${at}${source}`, at, level: "info", source, message });

const dep = (over: Partial<Deployment>) => ({ status: "succeeded", stages: [], logs: [], ...over }) as Deployment;

const states = (d: Deployment) => deploymentSteps(d).map((s) => `${s.label}:${s.state}`);

test("a Git deploy has three steps, an image deploy two", () => {
  expect(deploymentSteps(dep({ stages: staged(GIT, "all") })).map((s) => s.label)).toEqual(["Build", "Deploy", "Health check"]);
  expect(deploymentSteps(dep({ stages: staged(IMAGE, "all") })).map((s) => s.label)).toEqual(["Deploy", "Health check"]);
});

test("a record with no stages has no steps", () => {
  expect(deploymentSteps(dep({}))).toEqual([]);
});

test("queued counts as the first step running", () => {
  const d = dep({ status: "queued", stages: staged(GIT, "queued") });
  expect(states(d)).toEqual(["Build:running", "Deploy:waiting", "Health check:waiting"]);
  expect(deploymentSteps(d)[0].stage).toBe("queued");
});

test("the step it's at runs, the ones before are done", () => {
  expect(states(dep({ status: "pushing", stages: staged(GIT, "pushing") }))).toEqual(["Build:running", "Deploy:waiting", "Health check:waiting"]);
  expect(states(dep({ status: "pulling", stages: staged(GIT, "pulling") }))).toEqual(["Build:done", "Deploy:running", "Health check:waiting"]);
  expect(states(dep({ status: "waiting_ready", stages: staged(GIT, "waiting_ready") }))).toEqual(["Build:done", "Deploy:done", "Health check:running"]);
  expect(states(dep({ status: "succeeded", stages: staged(GIT, "all") }))).toEqual(["Build:done", "Deploy:done", "Health check:done"]);
});

test("a failure marks its step, and the rest never ran", () => {
  const d = dep({ status: "failed", stages: staged(GIT, "building"), failure: { stage: "building", reason: "BuildFailed", message: "no" } });
  expect(states(d)).toEqual(["Build:failed", "Deploy:waiting", "Health check:waiting"]);
  const late = dep({ status: "failed", stages: staged(GIT, "waiting_ready"), failure: { stage: "waiting_ready", reason: "Unhealthy", message: "no" } });
  expect(states(late)).toEqual(["Build:done", "Deploy:done", "Health check:failed"]);
});

test("rolling back keeps the failed step failed", () => {
  const d = dep({ status: "rolling_back", stages: staged(GIT, "starting"), failure: { stage: "starting", reason: "CrashLoop", message: "no" } });
  expect(states(d)).toEqual(["Build:done", "Deploy:failed", "Health check:waiting"]);
});

test("a failure with no stage of its own falls on the last step that started", () => {
  expect(states(dep({ status: "failed", stages: staged(GIT, "applying") }))).toEqual(["Build:done", "Deploy:failed", "Health check:waiting"]);
});

test("cancelled stops the step it was at", () => {
  expect(states(dep({ status: "cancelled", stages: staged(GIT, "scheduling") }))).toEqual(["Build:done", "Deploy:stopped", "Health check:waiting"]);
});

test("a step's times span its stages", () => {
  const [build, deploy, health] = deploymentSteps(dep({ status: "starting", stages: staged(GIT, "starting") }));
  // Queued starts the first step: 1000. Pushing ends at 31000.
  expect([build.startedAt, build.finishedAt]).toEqual([1000, 31_000]);
  expect([deploy.startedAt, deploy.finishedAt]).toEqual([31_000, undefined]);
  expect([health.startedAt, health.finishedAt]).toEqual([undefined, undefined]);
});

test("lines go to the step that had started when they were written", () => {
  const logs = [
    line(900, "pyo", "queued"), // before anything started
    line(12_000, "builder", "building"),
    line(35_000, "pyo-agent", "applying"),
    line(62_000, "pyo-agent", "started"),
    line(72_000, "pyo-agent", "1/1 ready"),
  ];
  const steps = deploymentSteps(dep({ stages: staged(GIT, "all"), logs }));
  expect(steps.map((s) => s.logs.map((l) => l.message))).toEqual([["queued", "building"], ["applying", "started"], ["1/1 ready"]]);
});

test("the builder's lines stay under Build, whatever its clock says", () => {
  // The builder's clock runs 30 s ahead: its line is stamped during Deploy.
  const logs = [line(45_000, "builder", "pushed"), line(46_000, "pyo-agent", "applying")];
  const steps = deploymentSteps(dep({ stages: staged(GIT, "all"), logs }));
  expect(steps[0].logs.map((l) => l.message)).toEqual(["pushed"]);
  expect(steps[1].logs.map((l) => l.message)).toEqual(["applying"]);
});

test("a rollback's own stage keeps its lines in the step before it", () => {
  const stages = staged(["queued", "rolling_back", "applying", "scheduling", "starting", "waiting_ready"], "all");
  const steps = deploymentSteps(dep({ stages, logs: [line(12_000, "pyo", "Rolling back to dpl_1")] }));
  expect(steps.map((s) => s.label)).toEqual(["Deploy", "Health check"]);
  expect(steps[0].logs).toHaveLength(1);
});
