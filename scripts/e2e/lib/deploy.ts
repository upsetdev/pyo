// Deploying a throwaway project on the test Pyo from a Compose file, with
// chosen domains, as scripts/update-traffic-e2e.sh does it: POST
// /compose/preview, then importCompose with the plan.

import { newId } from "./api";
import { answers } from "./http";
import type { Ctx, Pyo } from "./types";
import { Fatal, waitFor } from "./wait";

/** A small HTTP server on port 80 that answers with the request it got. */
export const ECHO_IMAGE = process.env.ECHO_IMAGE ?? "docker.io/traefik/whoami:v1.11.0";

export type Project = { id: string; name: string; services: Record<string, string> };

/**
 * Imports `compose` as a new project named `name` on the shared Pyo's
 * cluster. `domains` gives services a hostname on their first port. The
 * project is deleted (with its volumes) when the test ends.
 */
export async function deployCompose(ctx: Ctx, name: string, compose: string, domains: Record<string, string> = {}): Promise<Project> {
  const pyo = ctx.pyo;
  const plan = await pyo.api.call("POST", "/api/v1/compose/preview", { teamId: pyo.teamId, clusterId: pyo.clusterId, file: compose });
  plan.project.name = name;
  plan.project.namespace = name;
  for (const s of plan.services) {
    if (domains[s.name]) s.ports[0].domain = domains[s.name];
  }
  ctx.cleanup(`delete project ${name}`, async () => {
    const id = await projectId(pyo, name);
    if (id) await pyo.api.op({ op: "deleteProject", id, deleteVolumes: true });
  });
  await pyo.api.op({ op: "importCompose", teamId: pyo.teamId, clusterId: pyo.clusterId, plan });
  const state = await pyo.api.state();
  const id = state.projects.find((p: any) => p.name === name)?.id;
  if (!id) throw new Error(`There's no project ${name} after the import.`);
  const services: Record<string, string> = {};
  for (const s of state.services.filter((s: any) => s.projectId === id)) services[s.name] = s.id;
  return { id, name, services };
}

async function projectId(pyo: Pyo, name: string): Promise<string | undefined> {
  return (await pyo.api.state()).projects.find((p: any) => p.name === name)?.id;
}

/** Why a deployment of the project failed, or null. */
export async function failedDeploy(pyo: Pyo, projectId: string): Promise<string | null> {
  const s = await pyo.api.state();
  const d = (s.deployments ?? []).find((d: any) => d.projectId === projectId && d.status === "failed");
  return d ? (d.failure?.message ?? d.failure?.reason ?? "Pyo gave no reason") : null;
}

/**
 * Waits until the project's first deployment succeeded, for a project with
 * no domain to wait on. Pyo refuses a redeploy while it runs.
 */
export async function waitDeployed(ctx: Ctx, project: Project, timeoutMs = 10 * 60_000): Promise<void> {
  const pyo = ctx.pyo;
  await waitFor(
    `${project.name} is deployed`,
    async () => {
      const why = await failedDeploy(pyo, project.id);
      if (why) throw new Fatal(`The deploy failed: ${why}`);
      const s = await pyo.api.state();
      return (s.deployments ?? []).some((d: any) => d.projectId === project.id && d.status === "succeeded");
    },
    { timeoutMs, log: ctx.log },
  );
}

/** Waits until https://host/ answers 200, and fails early when the project's deploy failed. */
export async function waitLive(ctx: Ctx, project: Project, host: string, timeoutMs = 10 * 60_000): Promise<void> {
  const pyo = ctx.pyo;
  await waitFor(
    `https://${host}/ answers 200`,
    async () => {
      const why = await failedDeploy(pyo, project.id);
      if (why) throw new Fatal(`The deploy failed: ${why}`);
      return answers(`https://${host}/`, { insecure: pyo.insecureTls });
    },
    { timeoutMs, log: ctx.log },
  );
}

/** Deploys a service again and waits until that deployment succeeded. */
export async function redeploy(ctx: Ctx, serviceId: string, timeoutMs = 10 * 60_000): Promise<string> {
  const pyo = ctx.pyo;
  const id = newId("dpl", ctx.run.id);
  await pyo.api.op({ op: "deploy", serviceId, deploymentId: id, trigger: "redeploy" });
  await waitDeployment(ctx, id, timeoutMs);
  return id;
}

export async function waitDeployment(ctx: Ctx, id: string, timeoutMs = 10 * 60_000): Promise<void> {
  await waitFor(
    `deployment ${id} succeeded`,
    async () => {
      const d = ((await ctx.pyo.api.state()).deployments ?? []).find((d: any) => d.id === id);
      if (d?.status === "failed" || d?.status === "cancelled") throw new Fatal(`Deployment ${id} ${d.status}: ${d.failure?.message ?? "no reason"}`);
      return d?.status === "succeeded";
    },
    { timeoutMs, log: ctx.log },
  );
}
