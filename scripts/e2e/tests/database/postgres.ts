// A Postgres database: create it, connect a service to it, query it from
// the service with psql over DATABASE_URL, restart it (on a Pyo with
// restartDatabase), and delete it.

import { newId } from "../../lib/api";
import { deployCompose, redeploy, waitDeployed } from "../../lib/deploy";
import { check, equal } from "../../lib/expect";
import type { Ctx, Test } from "../../lib/types";
import { waitFor } from "../../lib/wait";

// psql, in an image that only waits (command below).
const CLIENT_IMAGE = process.env.PSQL_IMAGE ?? "docker.io/library/postgres:18-alpine";

export default {
  name: "Postgres: create, connect a service, query, restart, delete",
  needs: { pyo: true },
  tags: ["database", "postgres"],
  async run(ctx) {
    const pyo = ctx.pyo;
    const name = ctx.name("pg");
    const id = newId("mdb", ctx.run.id);
    const db = async () => (await pyo.api.state()).databases?.find((d: any) => d.id === id);

    await ctx.step("create the database", async () => {
      // Runs after the project's delete (last registered, first run). Pyo
      // refuses while a service is still connected, so it tries again.
      ctx.cleanup(`delete database ${name}`, () =>
        waitFor(
          `${name} is deleted`,
          async () => {
            if (!(await db())) return true;
            await pyo.api.op({ op: "updateDatabase", id, deletionProtection: false });
            await pyo.api.op({ op: "deleteDatabase", id });
            return false;
          },
          { timeoutMs: 5 * 60_000, everyMs: 10_000 },
        ),
      );
      await pyo.api.op({ op: "createDatabase", id, teamId: pyo.teamId, clusterId: pyo.clusterId, name, engine: "postgres", size: "small", instances: 1 });
    });
    await ctx.step("it's ready", () => waitReady(ctx, db, 15 * 60_000));

    // The image exposes 5432, but the client only sleeps: no health check
    // on a port nothing listens on.
    const project = await ctx.step("deploy a service with psql", async () => {
      const p = await deployCompose(ctx, ctx.name("pg-client"), `services:\n  client:\n    image: ${CLIENT_IMAGE}\n    command: ["sleep", "infinity"]\n    healthcheck:\n      disable: true\n`);
      await waitDeployed(ctx, p);
      return p;
    });
    const client = project!.services.client;
    await ctx.step("connect it, and deploy it again for the variables", async () => {
      await pyo.api.op({ op: "connectDatabase", id, serviceId: client });
      await redeploy(ctx, client);
    });
    await ctx.step("the service queries the database", () => query(ctx, project!.name));

    const canRestart = await pyo.api.hasOp("restartDatabase");
    await ctx.step(
      "restart it, and it answers again",
      async () => {
        // TODO(unverified): restartDatabase is on feat/db-restart; its answer isn't read here, only the database's state after.
        await pyo.api.op({ op: "restartDatabase", id });
        await Bun.sleep(10_000);
        await waitReady(ctx, db, 10 * 60_000);
        await waitFor("the service queries it again", () => query(ctx, project!.name).then(() => true), { timeoutMs: 5 * 60_000, log: ctx.log });
      },
      { skipIf: canRestart ? null : "this Pyo has no restartDatabase op (feat/db-restart)" },
    );

    await ctx.step("disconnect and delete it", async () => {
      await pyo.api.op({ op: "disconnectDatabase", id, serviceId: client });
      // A new database has deletion protection on.
      await pyo.api.op({ op: "updateDatabase", id, deletionProtection: false });
      await pyo.api.op({ op: "deleteDatabase", id });
      await waitFor(`${name} is gone`, async () => !(await db()), { timeoutMs: 5 * 60_000, log: ctx.log });
    });
  },
} satisfies Test;

async function waitReady(ctx: Ctx, db: () => Promise<any>, timeoutMs: number) {
  await waitFor(
    "the database is Ready",
    async () => {
      const d = await db();
      if (d?.status?.phase === "Failed") throw new Error(`The database failed: ${d.status.message ?? "no reason"}`);
      return d?.status?.phase === "Ready";
    },
    { timeoutMs, log: ctx.log },
  );
}

/** psql in the service, over DATABASE_URL (through the pooler). */
async function query(ctx: Ctx, project: string) {
  const cli = await ctx.pyo.cli();
  const r = await cli.run(["exec", "-s", `${project}/client`, "-T", "--", "sh", "-c", `psql "$DATABASE_URL" -tAc 'select 40 + 2'`], {
    check: false,
    timeoutMs: 120_000,
  });
  check(r.code === 0, `psql in the service failed (exit ${r.code}): ${(r.stderr || r.stdout).trim().split("\n").slice(-2).join(" ")}`);
  equal(r.stdout.trim(), "42", "psql's answer");
}
