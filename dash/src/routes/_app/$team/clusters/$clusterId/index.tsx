import { createFileRoute } from "@tanstack/react-router";
import { StatGrid, StatTile } from "~/components/ui/Stat";
import { useState } from "react";
import { ArrowsClockwiseIcon, GraphicsCardIcon } from "@phosphor-icons/react";
import { ClusterCommandDialog } from "~/components/pyo/AgentInstall";
import { Badge, LabelRow, Facts } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { StatusNote } from "~/components/ui/StatusNote";
import { ServerMetrics } from "~/components/pyo/ServerMetrics";
import { ActivityRows } from "~/components/pyo/widgets";
import { PlaceFlags } from "~/components/ui/Flag";
import { Select } from "~/components/ui/Field";
import { Callout, Panel } from "~/components/ui/Panel";
import { placesOf } from "~/lib/pyo/location";
import { gpuSummary } from "~/lib/pyo/format";
import { plural, portsTakenText } from "~/lib/pyo/format";
import {
  activityIn,
  clusterByRef,
  clusterSummary,
  serversOf,
  listedServices, usePyo,
} from "~/lib/pyo/store";

export const Route = createFileRoute("/_app/$team/clusters/$clusterId/")({
  component: ClusterOverview,
});

const RANGES = [
  { value: "1h", label: "Last hour" },
  { value: "24h", label: "Last 24 hours" },
  { value: "7d", label: "Last 7 days" },
  { value: "30d", label: "Last 30 days" },
];

// A cluster at a glance: its health, then CPU, memory and pods over time
// (from the samples Pyo keeps every minute), per server and per service.
function ClusterOverview() {
  const { clusterId } = Route.useParams();
  const s = usePyo();
  const [range, setRange] = useState("24h");
  const [showCommand, setShowCommand] = useState(false);
  const c = clusterByRef(s, clusterId);
  if (!c) return null;
  const sum = clusterSummary(s, c);
  const nodes = serversOf(s, c.id);
  const services = listedServices(s).filter((a) => a.clusterId === c.id);
  const running = services.filter((a) => a.status === "running").length;
  const places = placesOf(c, s.servers);
  const events = activityIn(s, c.teamId)
    .filter((e) => e.clusterId === c.id)
    .slice(0, 8);
  return (
    <div className="space-y-8">
      <ClusterCommandDialog
        cluster={c}
        open={showCommand}
        onClose={() => setShowCommand(false)}
      />
      {c.status === "pending" ? (
        <StatusNote
          tone="progress"
          icon={<ArrowsClockwiseIcon size={15} className="animate-spin" />}
          title="Setting up"
          action={
            <Button
              size="xs"
              variant="secondary"
              onClick={() => setShowCommand(true)}
            >
              {c.connectExpiresAt && c.connectExpiresAt < Date.now()
                ? "New command"
                : "Show install command"}
            </Button>
          }
        >
          {c.connectExpiresAt && c.connectExpiresAt < Date.now()
            ? "The install command expired. Get a new one and run it on the machine."
            : "Waiting for the agent\u2019s first report. Run the install command on the machine to connect it."}
        </StatusNote>
      ) : c.status === "unreachable" ? (
        <Callout tone="danger" title="Cluster unreachable">
          The agent stopped reporting. Workloads may still run.
        </Callout>
      ) : c.status === "degraded" ? (
        <Callout tone="warning" title="Cluster degraded">
          {sum.servers - sum.readyServers} of {plural(sum.servers, "server")} offline.
        </Callout>
      ) : null}
      {c.status !== "pending" && c.capabilities.gatewayPortsTaken?.length ? (
        <Callout tone="warning" title="Gateway">
          {c.capabilities.gatewayPortsTaken.map((t) => (
            <span key={t.server} className="block">
              {portsTakenText(t)}.
            </span>
          ))}
        </Callout>
      ) : null}

      <StatGrid cols="grid-cols-2 lg:grid-cols-4">
        <StatTile
          label="Servers online"
          value={`${sum.readyServers}/${sum.servers}`}
          sub={`${sum.controlPlane} main`}
          tone={sum.readyServers < sum.servers ? "warning" : undefined}
        />
        <StatTile
          label="Services"
          value={services.length}
          sub={`${running} running`}
          tone={running < services.length ? "warning" : undefined}
        />
        <StatTile
          label="Workloads"
          value={sum.workloads}
          sub={
            <LabelRow>
              {`${sum.unhealthyWorkloads} unhealthy`}
              <Badge>{`${sum.pods} containers`}</Badge>
            </LabelRow>
          }
          tone={sum.unhealthyWorkloads ? "warning" : undefined}
        />
        <StatTile
          label={places.length === 1 ? "Region" : "Regions"}
          value={
            <span className="flex items-center gap-2">
              <PlaceFlags places={places.map((p) => p.location)} size={26} />
              {places.length > 1 ? places.length : null}
            </span>
          }
          sub={plural(nodes.length, "server")}
        />
      </StatGrid>
      {gpuSummary(nodes) ? (
        <p className="-mt-5 flex items-center gap-1.5 text-[12.5px] text-muted-foreground">
          <GraphicsCardIcon size={14} aria-hidden />
          GPUs:<Facts parts={gpuSummary(nodes)!} />
          {nodes.reduce((t, n) => t + (n.gpusUsed ?? 0), 0) ? (
            <Badge>{`${nodes.reduce((t, n) => t + (n.gpusUsed ?? 0), 0)} in use`}</Badge>
          ) : null}
        </p>
      ) : null}

      <section aria-labelledby="usage-h" className="space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 id="usage-h" className="text-[15px] font-semibold">
            Usage
          </h2>
          <div className="w-40 sm:w-44">
            <Select
              value={range}
              onChange={(e) => setRange(e.target.value)}
              aria-label="Time range"
              heading="Time range"
            >
              {RANGES.map((r) => (
                <option key={r.value} value={r.value}>
                  {r.label}
                </option>
              ))}
            </Select>
          </div>
        </div>
        {c.status === "unreachable" ? (
          <p className="text-[12.5px] text-muted-foreground">
            No new samples while unreachable.
          </p>
        ) : null}
        <ServerMetrics team={c.teamId} cluster={c.id} range={range} inCluster />
      </section>

      <Panel title="Recent events">
        <ActivityRows events={events} emptyTitle="Nothing happened here yet" />
      </Panel>
    </div>
  );
}
