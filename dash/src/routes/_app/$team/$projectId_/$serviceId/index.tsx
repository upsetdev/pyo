import { AppLink } from "~/components/ui/AppLink";
import { Layered } from "~/components/ui/Layered";
import {
  ArrowClockwiseIcon,
  ArrowCounterClockwiseIcon,
  ArrowsDownUpIcon,
  ChartLineUpIcon,
  CircleNotchIcon,
  ClockIcon,
  CpuIcon,
  DatabaseIcon,
  FileIcon,
  GitBranchIcon,
  GlobeSimpleIcon,
  HardDrivesIcon,
  HashIcon,
  HeartbeatIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  MapPinIcon,
  MinusCircleIcon,
  PlayIcon,
  PulseIcon as StatusIcon,
  RocketLaunchIcon,
  SlidersHorizontalIcon,
  StackIcon,
  TimerIcon,
  WarningCircleIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { DetailRow, Group } from "~/components/ui/Grouped";
import { createFileRoute, Link, useNavigate } from "@tanstack/react-router";
import { servicePlaces, SourcePill } from "~/components/pyo/ProjectCard";
import { PlaceFlags } from "~/components/ui/Flag";
import { locationLabel } from "~/lib/pyo/location";
import { TrafficCanvas } from "~/components/pyo/TrafficCanvas";
import { ServerRole } from "~/components/pyo/infra";
import { ConnectionsCard, hasPublicPorts } from "~/components/pyo/ConnectionsCard";
import { useState, type ReactNode } from "react";
import { previousVersion, RollbackDialog, TRIGGER_LABEL } from "~/components/pyo/DeploymentsTable";
import { deployStatus } from "~/components/pyo/lists";
import { DeploymentStatusBadge, Dot, Badge, LabelRow } from "~/components/ui/Badge";
import { Button, ButtonLink } from "~/components/ui/Button";
import { Meter, Skeleton } from "~/components/ui/Panel";
import { StatusNote, type NoteTone } from "~/components/ui/StatusNote";
import { CopyButton } from "~/components/ui/Table";
import {
  compact,
  cpu,
  domainUrl,
  duration,
  mem,
  pct,
  rate,
  timeAgo,
} from "~/lib/pyo/format";
import { teamPath, currentSlug } from "~/lib/pyo/paths";
import { useQuery } from "~/lib/pyo/query";
import {
  deploymentPath,
  activeDeploymentFor,
  desiredReplicas,
  usePyo,
  type PyoState,
  clusterRef,
  serviceParams,
  servicePath,
  serviceIdOf,
} from "~/lib/pyo/store";
import type { Application, Deployment } from "~/lib/pyo/types";

export const Route = createFileRoute("/_app/$team/$projectId_/$serviceId/")({
  component: AppOverview,
});

// Like a project page on Vercel: the live version (with a one-click
// rollback) beside how hard it's working, then its traffic and the latest
// deployments.

function AppOverview() {
  const serviceId = serviceIdOf(Route.useParams());
  const s = usePyo();
  const navigate = useNavigate();
  const [rollbackTo, setRollbackTo] = useState<Deployment | null>(null);
  const app = s.services.find((a) => a.id === serviceId);
  if (!app) return null;
  const current = s.deployments.find((d) => d.id === app.currentDeploymentId);
  const active = activeDeploymentFor(s, app.id);
  const deployments = s.deployments
    .filter((d) => d.serviceId === app.id)
    .sort((a, b) => b.createdAt - a.createdAt);

  const previous = previousVersion(s, app.id);
  const latest = deployments[0];

  return (
    <div className="space-y-7">
      <Attention
        app={app}
        activeId={active?.id}
        current={current}
        latest={latest}
        s={s}
        onRollback={setRollbackTo}
      />
      {app.workloadKind === "CronJob" ? null : <TrafficCanvas app={app} />}
      <div className="grid items-start gap-7 lg:grid-cols-2">
        <Production
          app={app}
          current={current}
          previous={active ? undefined : previous}
          onRollback={setRollbackTo}
        />
        <Resources app={app} s={s} />
      </div>
      {app.workloadKind !== "CronJob" && hasPublicPorts(app) ? (
        <ConnectionsCard app={app} />
      ) : null}
      <RecentDeployments app={app} deployments={deployments} />
      <RollbackDialog
        s={s}
        to={rollbackTo}
        onClose={() => setRollbackTo(null)}
        onDone={(id) =>
          void navigate({ href: teamPath(currentSlug(), deploymentPath(id)) })
        }
      />
    </div>
  );
}

// ── Production ───────────────────────────────────────────────────────────────

function Production({
  app,
  current,
  previous,
  onRollback,
}: {
  app: Application;
  current?: Deployment;
  previous?: Deployment;
  onRollback: (d: Deployment) => void;
}) {
  const s = usePyo();
  const team = currentSlug();
  const stopped = app.status === "stopped";
  const cron = app.workloadKind === "CronJob";
  const want = stopped ? 0 : desiredReplicas(app);
  const ready = app.runtime.readyReplicas;
  const domains = app.domains;
  const src = current?.source ?? app.source;

  const places = servicePlaces(s, app);
  // How its project's other services reach it.
  const port = app.ports[0]?.containerPort;
  const namespace = s.projects.find((p) => p.id === app.projectId)?.namespace;
  const internal = !cron && port && namespace ? `${app.name}.${namespace}:${port}` : null;
  const revision =
    src.type === "git"
      ? src.commit ||
        (current?.revisionLabel && current.revisionLabel !== src.branch
          ? current.revisionLabel
          : src.branch)
      : src.type === "image" || src.type === "template"
        ? src.reference
        : undefined;
  return (
    <Layered
      bare
      title={
        <>
          <RocketLaunchIcon size={14} weight="fill" /> Production
        </>
      }
      action={
        current ? (
          <LabelRow className="text-[12px] text-muted-foreground">
            <AppLink href={deploymentPath(current.id)} className="transition-colors hover:text-foreground">
              Build logs
            </AppLink>
            {previous ? (
              <button
                type="button"
                onClick={() => onRollback(previous)}
                title={`Go back to ${previous.revisionLabel || previous.id}, deployed ${timeAgo(previous.createdAt)}`}
                className="transition-colors hover:text-foreground"
              >
                Rollback
              </button>
            ) : null}
          </LabelRow>
        ) : null
      }
    >
      <Group>
          <DetailRow icon={StatusIcon} label="Status">
            {current ? (
              <>
                <span className="text-[12px] text-muted-foreground">
                  {timeAgo(current.finishedAt ?? current.createdAt)}
                </span>
                <DeploymentStatusBadge status={current.status} />
              </>
            ) : (
              <span className="text-muted-foreground">Not deployed</span>
            )}
          </DetailRow>
          <DetailRow icon={HashIcon} label="Deployment">
            {current ? (
              <AppLink
                href={deploymentPath(current.id)}
                className="truncate font-mono text-[12px] hover:text-primary"
              >
                {current.id}
              </AppLink>
            ) : (
              <span className="text-muted-foreground">None yet</span>
            )}
          </DetailRow>
          {cron ? null : (
            <DetailRow icon={GlobeSimpleIcon} label={domains.length > 1 ? "Domains" : "Domain"}>
              {domains.length ? (
                <>
                  <a
                    href={domainUrl(domains[0])}
                    target="_blank"
                    rel="noreferrer"
                    className="truncate hover:text-primary"
                  >
                    {domains[0].hostname}
                  </a>
                  {domains[0].status !== "active" ? (
                    <span className="shrink-0 text-[12px] text-warning">
                      {domains[0].status === "error" ? "DNS error" : "Waiting for DNS"}
                    </span>
                  ) : null}
                  {domains.length > 1 ? (
                    <Link
                      to="/$team/$projectId/$serviceId/domains"
                      params={{ team, ...serviceParams(app.id) }}
                      className="shrink-0 rounded-full bg-accent px-1.5 text-[11.5px] tabular-nums text-muted-foreground hover:text-foreground"
                    >
                      +{domains.length - 1}
                    </Link>
                  ) : null}
                </>
              ) : (
                <>
                  <span className="inline-flex items-center gap-1.5 text-muted-foreground">
                    <LockSimpleIcon size={12} /> Private
                  </span>
                  <Link
                    to="/$team/$projectId/$serviceId/domains"
                    params={{ team, ...serviceParams(app.id) }}
                    className="text-[12.5px] text-primary hover:underline"
                  >
                    Add domain
                  </Link>
                </>
              )}
            </DetailRow>
          )}
          {internal ? (
            <DetailRow icon={LinkSimpleIcon} label="Internal">
              <span className="truncate font-mono text-[12px]" title={internal}>
                {internal}
              </span>
              <CopyButton value={internal} label="Copy the internal address" className="-my-1" />
            </DetailRow>
          ) : null}
          <DetailRow icon={GitBranchIcon} label="Source">
            {/* One label: repo and deployed commit, or image and tag. */}
            <SourcePill source={src} revision={revision} />
          </DetailRow>
          {cron ? (
            <>
              <DetailRow icon={ClockIcon} label="Schedule">
                <span className="font-mono text-[12px]">{app.schedule} UTC</span>
              </DetailRow>
              <DetailRow icon={PlayIcon} label="Last run">
                <LastRun app={app} />
              </DetailRow>
            </>
          ) : app.runtime.static ? (
            <DetailRow icon={FileIcon} label="Served as">
              Static files
            </DetailRow>
          ) : (
            <DetailRow icon={StackIcon} label="Replicas">
              <span className="flex gap-0.5" aria-hidden>
                {Array.from({ length: Math.min(Math.max(want, 1), 12) }, (_, i) => (
                  <span
                    key={i}
                    className={`h-3.5 w-1.5 rounded-[2px] ${want === 0 ? "bg-accent" : i < ready ? "bg-success" : "bg-destructive/70"}`}
                  />
                ))}
              </span>
              <LabelRow className="tabular-nums">
                <span>
                  {ready} <span className="text-muted-foreground">of {want} ready</span>
                </span>
                {app.autoscale ? (
                  <Badge>
                    autoscaling {app.autoscale.min}–{app.autoscale.max}
                  </Badge>
                ) : null}
              </LabelRow>
            </DetailRow>
          )}
          {cron || app.runtime.static || app.healthCheck.type === "none" ? null : (
            <DetailRow icon={HeartbeatIcon} label="Health check">
              <span className="truncate font-mono text-[12px]">
                {app.healthCheck.type === "http"
                  ? `HTTP ${app.healthCheck.path || "/"}`
                  : app.healthCheck.type === "tcp"
                    ? `TCP :${app.healthCheck.port}`
                    : "Command"}
              </span>
            </DetailRow>
          )}
          {cron ? null : (
            <DetailRow icon={TimerIcon} label="Uptime">
              {app.runtime.since && !stopped ? (
                <span className="tabular-nums">{duration(Date.now() - app.runtime.since)}</span>
              ) : (
                <span className="text-muted-foreground">Not running</span>
              )}
            </DetailRow>
          )}
          <DetailRow icon={MapPinIcon} label={places.length > 1 ? "Regions" : "Region"}>
            {!places.length ? (
              <span className="text-muted-foreground">Unknown</span>
            ) : (
              <>
                <span className="truncate">
                  {places.length === 1 ? locationLabel(places[0]) : `${places.length} regions`}
                </span>
                <PlaceFlags places={places} size={20} />
              </>
            )}
          </DetailRow>
      </Group>
    </Layered>
  );
}

// ── Recent deployments ──────────────────────────────────────────────────────

/** The latest few, each a row to its page; all of them on the Deployments tab. */
function RecentDeployments({ app, deployments }: { app: Application; deployments: Deployment[] }) {
  return (
    <Layered
      bare
      title={<><RocketLaunchIcon size={14} weight="fill" /> Recent deployments</>}
      action={
        deployments.length ? (
          <Link
            to="/$team/$projectId/$serviceId/deployments"
            params={{ team: currentSlug(), ...serviceParams(app.id) }}
            className="text-[12px] text-muted-foreground transition-colors hover:text-foreground"
          >
            View all ({deployments.length})
          </Link>
        ) : null
      }
    >
      <Group>
        {deployments.length ? (
          deployments.slice(0, 5).map((d) => {
            const st = deployStatus(d.status);
            const what = d.revisionLabel || (d.source.type === "git" ? d.source.branch : "");
            return (
              <AppLink
                key={d.id}
                href={deploymentPath(d.id)}
                className="flex items-center gap-3 px-3.5 py-2.5 transition-colors hover:bg-accent/60"
              >
                <Dot tone={st.tone} className="h-2 w-2" />
                <span className="min-w-0 flex-1">
                  <span className="block text-[13px] font-medium">
                    <LabelRow>
                      <span className="truncate">{TRIGGER_LABEL[d.trigger]}</span>
                      {what ? <Badge>{what}</Badge> : null}
                    </LabelRow>
                  </span>
                  <span className="mt-0.5 block text-[12px] text-muted-foreground">
                    <LabelRow>
                      <span className={`truncate ${st.tone === "danger" ? "text-destructive" : ""}`}>{st.label}</span>
                      <Badge>{d.actor}</Badge>
                      <Badge>{timeAgo(d.createdAt)}</Badge>
                    </LabelRow>
                  </span>
                </span>
                <span className="shrink-0 text-[12px] tabular-nums text-muted-foreground">
                  {d.autoRolledBack ? "Rolled back" : d.finishedAt ? duration(d.finishedAt - d.createdAt) : ""}
                </span>
              </AppLink>
            );
          })
        ) : (
          <DetailRow icon={RocketLaunchIcon} label="No deployments yet">
            {null}
          </DetailRow>
        )}
      </Group>
    </Layered>
  );
}

function LastRun({ app }: { app: Application }) {
  const run = app.runtime.lastRun;
  if (!run) return <span className="text-muted-foreground">Not run yet</span>;
  return (
    <span>
      {run.succeeded == null
        ? "Running"
        : run.succeeded
          ? "Succeeded"
          : "Failed"}{" "}
      <span className="text-muted-foreground">{timeAgo(run.startedAt)}</span>
    </span>
  );
}

// ── Resources ────────────────────────────────────────────────────────────────

function Resources({ app, s }: { app: Application; s: PyoState }) {
  const team = currentSlug();
  const stopped = app.status === "stopped";
  const n = Math.max(1, stopped ? 0 : desiredReplicas(app));
  // Servers its pods run on, as the agent last saw them.
  const workload = s.systemWorkloads.find((w) => w.serviceId === app.id);
  // Volumes that report their use get a meter each.
  const volumes = s.volumes.filter((v) => v.serviceId === app.id && v.usedGi != null);
  const nodes = (workload?.servers ?? []).map((name) => ({
    name,
    node: s.servers.find((x) => x.name === name && x.clusterId === app.clusterId),
  }));
  return (
    <Layered
      bare
      title={<><CpuIcon size={14} weight="fill" /> Resources</>}
      action={
        <AppLink
          href={servicePath(app.id, "resources")}
          className="text-[12px] text-muted-foreground transition-colors hover:text-foreground"
        >
          Edit
        </AppLink>
      }
    >
      <div className="space-y-2">
        <Group>
          <div className="space-y-4 px-3.5 py-3.5">
            <Usage label="CPU" used={app.runtime.cpuMillis} max={app.resources.cpuLimit * n} fmt={cpu} />
            <Usage label="Memory" used={app.runtime.memoryMi} max={app.resources.memoryLimit * n} fmt={mem} />
            {volumes.map((v) => (
              <Usage
                key={v.id}
                label={<>Storage <Badge mono>{v.name}</Badge></>}
                used={(v.usedGi ?? 0) * 1024}
                max={v.sizeGi * 1024}
                fmt={mem}
              />
            ))}
          </div>
          <DetailRow icon={SlidersHorizontalIcon} label="Per replica">
            <LabelRow>
              {cpu(app.resources.cpuLimit)}
              <Badge>{mem(app.resources.memoryLimit)}</Badge>
            </LabelRow>
          </DetailRow>
          <DetailRow icon={ArrowsDownUpIcon} label="Network">
            <span className="tabular-nums">
              {app.runtime.netRxBps == null && app.runtime.netTxBps == null ? (
                "—"
              ) : (
                <LabelRow>
                  <span>
                    {rate(app.runtime.netRxBps)} <span className="text-muted-foreground">in</span>
                  </span>
                  <Badge>{rate(app.runtime.netTxBps)} out</Badge>
                </LabelRow>
              )}
            </span>
          </DetailRow>
          {volumes.length ? null : (
            <DetailRow icon={DatabaseIcon} label="Storage used">
              <span className="tabular-nums">
                {app.runtime.storageMi == null ? "—" : mem(app.runtime.storageMi)}
              </span>
            </DetailRow>
          )}
          <DetailRow icon={ArrowClockwiseIcon} label="Restarts">
            <span className={`tabular-nums ${app.runtime.restarts > 5 ? "text-destructive" : ""}`}>
              {app.runtime.restarts}
            </span>
          </DetailRow>
        </Group>
        <Group>
          {nodes.length ? (
            nodes.map(({ name, node }) => (
              <Link
                key={name}
                to="/$team/clusters/$clusterId/$serverId"
                params={{
                  team,
                  clusterId: clusterRef(s, app.clusterId),
                  serverId: name,
                }}
                className="flex min-h-10 items-center gap-2.5 px-3.5 py-2 text-[13px] transition-colors hover:bg-accent/60"
              >
                <HardDrivesIcon size={14} className="shrink-0 text-muted-foreground" />
                <span className="truncate">{name}</span>
                <Dot tone={node?.status === "ready" ? "success" : node ? "danger" : "neutral"} />
                <span className="ml-auto shrink-0 text-[12px] text-muted-foreground">
                  {node ? (
                    node.status === "ready" ? (
                      <ServerRole node={node} focusable={false} />
                    ) : (
                      "Offline"
                    )
                  ) : null}
                </span>
              </Link>
            ))
          ) : (
            <DetailRow icon={HardDrivesIcon} label="Running on">
              <span className="text-muted-foreground">
                {stopped ? "Nothing while it's stopped" : "Waiting for the agent"}
              </span>
            </DetailRow>
          )}
        </Group>
      </div>
    </Layered>
  );
}

function Usage({
  label,
  used,
  max,
  fmt,
}: {
  label: ReactNode;
  used: number;
  max: number;
  fmt: (v: number) => string;
}) {
  return (
    <div>
      <div className="mb-1.5 flex items-baseline justify-between text-[12.5px]">
        <span className="inline-flex items-center gap-1.5 text-muted-foreground">{label}</span>
        <span className="tabular-nums">
          {fmt(used)}{" "}
          <span className="text-muted-foreground">/ {fmt(max)}</span>
        </span>
      </div>
      <Meter value={used} max={max} label={`${label} use`} />
    </div>
  );
}

// ── Attention ────────────────────────────────────────────────────────────────

/** Only when something is off or in motion; a healthy app needs no banner. */
function Attention({
  app,
  activeId,
  current,
  latest,
  s,
  onRollback,
}: {
  app: Application;
  activeId?: string;
  current?: Deployment;
  latest?: Deployment;
  s: PyoState;
  onRollback: (d: Deployment) => void;
}) {
  const { readyReplicas: ready, restarts } = app.runtime;
  const restarted = restarts
    ? ` Restarted ${restarts} ${restarts === 1 ? "time" : "times"}.`
    : "";
  const link = (href: string, label: string) => (
    <ButtonLink href={href} size="xs" variant="secondary">
      {label}
    </ButtonLink>
  );
  const logs = link(servicePath(app.id, "logs"), "View logs");
  const undoTo =
    current?.trigger === "rollback" && current.rollbackFrom
      ? s.deployments.find(
          (d) =>
            d.id === current.rollbackFrom &&
            d.status === "succeeded" &&
            !d.imageExpired,
        )
      : undefined;
  let note: {
    tone: NoteTone;
    icon: ReactNode;
    title: string;
    body: string;
    action?: ReactNode;
  } | null = null;

  if (activeId)
    note = {
      tone: "progress",
      icon: <CircleNotchIcon size={15} className="animate-spin" />,
      title: "Deploying…",
      body: "Rolling out. The current version serves until it's ready.",
      action: link(deploymentPath(activeId), "See logs"),
    };
  else if (
    latest &&
    latest.id !== current?.id &&
    latest.autoRolledBack &&
    (latest.status === "failed" || latest.status === "cancelled")
  )
    note = {
      tone: "warning",
      icon: <ArrowCounterClockwiseIcon size={15} />,
      title:
        latest.status === "failed"
          ? "Last deploy failed, so it was rolled back"
          : "Deploy cancelled and rolled back",
      body: `${latest.failure?.message ? `${latest.failure.message} ` : ""}The previous version is serving, so nothing changed for your users.`,
      action: link(deploymentPath(latest.id), "See what happened"),
    };
  else if (!current && app.status !== "running")
    note = {
      tone: "neutral",
      icon: <MinusCircleIcon size={15} />,
      title: "Not deployed yet",
      body: "Deploy it to start it on your cluster.",
    };
  else if (app.status === "degraded" && (app.runtime.waiting ?? 0) > 0)
    note = {
      tone: "warning",
      icon: <WarningIcon size={15} />,
      title: "Waiting for room",
      body: `${ready} of ${desiredReplicas(app)} replicas are running. The rest start when your servers have room.`,
    };
  else if (app.status === "degraded")
    note = {
      tone: "warning",
      icon: <WarningIcon size={15} />,
      title: "Partly running",
      body: `${ready} of ${desiredReplicas(app)} replicas are healthy.${restarted}`,
      action: logs,
    };
  else if (app.status === "failed")
    note = {
      tone: "danger",
      icon: <WarningCircleIcon size={15} />,
      title: "Down",
      body: `It crashed or isn't passing its health check.${restarted}`,
      action: logs,
    };
  else if (app.status === "stopped")
    note = {
      tone: "neutral",
      icon: <MinusCircleIcon size={15} />,
      title: "Stopped",
      body: "Scaled to zero. Settings and data are kept. Deploy to start it again.",
    };
  else if (current?.trigger === "rollback")
    note = {
      tone: "neutral",
      icon: <ArrowCounterClockwiseIcon size={15} />,
      title: `Rolled back to ${current.revisionLabel || "an earlier version"}`,
      body: `${current.actor} rolled back ${timeAgo(current.createdAt)}. The next deploy uses your saved settings.`,
      action: undoTo ? (
        <Button
          size="xs"
          variant="secondary"
          onClick={() => onRollback(undoTo)}
        >
          Undo rollback
        </Button>
      ) : undefined,
    };
  else if (restarts > 5)
    note = {
      tone: "warning",
      icon: <WarningIcon size={15} />,
      title: "Running, but restarting",
      body: `It has restarted ${restarts} times. Check its logs for the cause.`,
      action: logs,
    };

  if (!note) return null;
  return (
    <StatusNote
      tone={note.tone}
      icon={note.icon}
      title={note.title}
      action={note.action}
    >
      {note.body}
    </StatusNote>
  );
}
