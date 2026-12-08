import { NodeHistory } from "~/components/pyo/NodeHistory";
import { StatGrid, StatTile } from "~/components/ui/Stat";
import {
  CalendarBlankIcon,
  CheckCircleIcon,
  ClockCounterClockwiseIcon,
  CpuIcon,
  CubeIcon,
  DesktopIcon,
  DotsThreeIcon,
  GlobeSimpleIcon,
  GraphicsCardIcon,
  HardDrivesIcon,
  HeartbeatIcon,
  IdentificationBadgeIcon,
  InfoIcon,
  LinkSimpleIcon,
  MapPinIcon,
  MemoryIcon,
  NetworkIcon,
  PackageIcon,
  QuestionIcon,
  SquaresFourIcon,
  StackIcon,
  TrashIcon,
  TreeStructureIcon,
  WarningCircleIcon,
  WrenchIcon,
} from "@phosphor-icons/react";
import { TagsBeside } from "~/components/ui/TagInput";
import { Switch } from "~/components/ui/Field";
import { RemovalNote } from "~/components/pyo/RemoveServer";
import { createFileRoute, Link } from "@tanstack/react-router";
import { PlaceFlags } from "~/components/ui/Flag";
import { Menu } from "~/components/ui/Menu";
import { CopyButton } from "~/components/ui/Table";
import type { ReactNode } from "react";
import { IconTile } from "~/components/pyo/common";
import {
  RegionName,
  ServerRole,
  serverRole,
  useNodeActions,
} from "~/components/pyo/infra";
import { regionOf } from "~/lib/pyo/location";
import { ActivityRows } from "~/components/pyo/widgets";
import { Badge, Dot, LabelRow, downLabel, type Tone } from "~/components/ui/Badge";
import { Button, ButtonLink } from "~/components/ui/Button";
import { DetailRow, Group, Row, Section } from "~/components/ui/Grouped";
import {
  Callout,
  EmptyState,
  Meter,
  Page,
  PageHeader,
  PageFrame,
} from "~/components/ui/Panel";
import { dateTime, gpuReason, gpuText } from "~/lib/pyo/format";
import {
  api,
  activityIn,
  clusterByRef,
  serverByRef,
  usePyo,
  workloadsOf,
  type PyoState,
  serviceParams,
} from "~/lib/pyo/store";
import type { Application, ClusterServer, Workload } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";
import { currentSlug } from "~/lib/pyo/paths";

export const Route = createFileRoute(
  "/_app/$team/clusters/$clusterId_/$serverId",
)({
  head: () => ({ meta: seo({ title: "Server" }) }),
  component: ServerPage,
});

function serverState(n: ClusterServer): { tone: Tone; label: string } {
  if (n.removal)
    return n.removal.state === "failed"
      ? { tone: "danger", label: "Removal failed" }
      : {
          tone: "warning",
          label: n.removal.state === "drained" ? "Drained" : "Removing",
        };
  if (n.status !== "ready") return { tone: "danger", label: downLabel(n.status) };
  if (n.maintenance) return { tone: "warning", label: "Maintenance" };
  if (!n.schedulable) return { tone: "warning", label: "Scheduling paused" };
  return { tone: "success", label: "Online" };
}

/** Workloads with a pod on this server, from the agent's last report. */
function workloadsOn(s: PyoState, n: ClusterServer, teamId: string): Workload[] {
  return workloadsOf(s, n.clusterId, teamId).filter((w) =>
    w.servers?.includes(n.name),
  );
}

/** Kubernetes node conditions in plain words. */
const CHECKS: Record<string, { label: string; healthy: "True" | "False" }> = {
  Ready: { label: "Reporting to the cluster", healthy: "True" },
  MemoryPressure: { label: "Memory", healthy: "False" },
  DiskPressure: { label: "Disk", healthy: "False" },
  PIDPressure: { label: "Processes", healthy: "False" },
};

function ServerPage() {
  const { clusterId, serverId } = Route.useParams();
  const s = usePyo();
  const { base, remove, editRegion, dialog } = useNodeActions();
  const inCluster = clusterByRef(s, clusterId);
  const n =
    s.servers.find(
      (x) =>
        x.clusterId === inCluster?.id && (x.name === serverId || x.id === serverId),
    ) ?? serverByRef(s, serverId);
  const c = n && s.clusters.find((x) => x.id === n.clusterId);
  if (!n || !c)
    return (
      <Page>
        <EmptyState
          icon={HardDrivesIcon}
          title="Server not found"
          description="It may have been removed from its cluster."
          action={
            <ButtonLink href="/clusters" size="sm" variant="secondary">
              All servers
            </ButtonLink>
          }
        />
      </Page>
    );

  const [schedule, maintenance] = base(n);
  const st = serverState(n);
  const off = n.status !== "ready";
  const running = workloadsOn(s, n, c.teamId);
  const events = activityIn(s, c.teamId).filter(
    (e) =>
      e.target.id === n.id ||
      (e.target.kind === "server" && e.target.label === n.name),
  );

  return (
    <PageFrame wide>
      <div className="space-y-7">
        <PageHeader
          icon={<IconTile icon={HardDrivesIcon} size="lg" />}
          title={
            <span className="flex items-center gap-2.5">
              <span className="truncate">{n.name}</span>
              <span className="inline-flex shrink-0 items-center gap-1.5 text-[13px] font-normal text-muted-foreground">
                <Dot tone={st.tone} className="h-2 w-2" />
                {st.label}
              </span>
              <span className="flex flex-wrap items-center gap-1 text-[13px] font-normal">
                <TagsBeside
                  name={n.name}
                  tags={n.tags}
                  suggestions={[...new Set(s.servers.flatMap((x) => x.tags ?? []))]}
                  hint="Used to place services, e.g. gpu."
                  onSave={(tags) => api.setServerTags(n.id, tags)}
                />
              </span>
            </span>
          }
          meta={
            <>
              {serverRole(n) ? (
                <span>
                  <ServerRole node={n} />
                </span>
              ) : null}
              <Link
                to="/$team/clusters/$clusterId"
                params={{ team: currentSlug(), clusterId: c.name }}
                className="inline-flex items-center gap-1.5 hover:text-foreground"
              >
                <TreeStructureIcon size={13} />
                {c.name}
              </Link>
              <span className="inline-flex items-center gap-1 font-mono">
                {n.internalIP}
                <CopyButton value={n.internalIP} label="Copy IP address" />
              </span>
              <span>k3s {n.kubeletVersion.replace(/\+k3s\d+$/, "")}</span>
              <PlaceFlags
                places={[n.location ?? c.location]}
                size={22}
                detail={
                  n.locationSource === "geoip"
                    ? "detected from its IP address"
                    : n.locationSource === "manual"
                      ? "set by hand"
                      : "detecting…"
                }
              />
            </>
          }
          actions={
            <>
              {!n.maintenance && !n.removal ? (
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={schedule.disabled}
                  onClick={schedule.onSelect}
                >
                  {schedule.label}
                </Button>
              ) : null}
              {!n.removal ? (
                <Button
                  variant={n.maintenance ? "primary" : "secondary"}
                  size="sm"
                  onClick={maintenance.onSelect}
                >
                  {maintenance.label}
                </Button>
              ) : null}
              <Menu
                label={`More for ${n.name}`}
                items={[
                  {
                    label: "Change region",
                    icon: <MapPinIcon size={14} />,
                    onSelect: () => editRegion(n),
                  },
                  { type: "separator" },
                  {
                    label: "Remove server",
                    icon: <TrashIcon size={14} />,
                    danger: true,
                    disabled: !!n.removal,
                    onSelect: () => remove(n),
                  },
                ]}
                trigger={(t) => (
                  <Button
                    {...t}
                    variant="ghost"
                    size="icon"
                    aria-label={`More for ${n.name}`}
                  >
                    <DotsThreeIcon size={16} weight="bold" />
                  </Button>
                )}
              />
            </>
          }
        />

        {n.removal ? (
          <RemovalNote n={n} />
        ) : off ? (
          <Callout
            tone="danger"
            icon={WarningCircleIcon}
            title={`${n.name} isn't responding`}
          >
            Not reporting. Workloads moved elsewhere.
          </Callout>
        ) : n.maintenance ? (
          <Callout tone="warning" title="In maintenance">
            Nothing new starts here.
          </Callout>
        ) : !n.schedulable ? (
          <Callout tone="warning" title="Scheduling paused">
            Nothing new starts here.
          </Callout>
        ) : null}

        <StatGrid cols="sm:grid-cols-2 lg:grid-cols-4">
          <Usage
            label="CPU"
            off={off}
            used={n.usage.cpu}
            total={n.capacity.cpu}
            unit="cores"
          />
          <Usage
            label="Memory"
            off={off}
            used={n.usage.memoryGi}
            total={n.capacity.memoryGi}
            unit="GB"
          />
          {n.usage.rootFs ? (
            <Usage
              label="Disk"
              off={off}
              used={n.usage.rootFs.usedGi}
              total={Math.round(n.usage.rootFs.capacityGi)}
              unit="GB"
              warnAt={0.85}
              badAt={0.95}
            />
          ) : (
            <StatTile label="Disk" value="—" sub="Not reported yet" />
          )}
          <StatTile
            label="Workloads"
            value={off ? "—" : running.length}
            sub={off ? "None while offline" : `${n.podCount} of ${n.capacity.pods} containers`}
          />
        </StatGrid>

        <NodeHistory team={c.teamId} clusterId={n.clusterId} node={n.name} />

        <div className="grid items-start gap-x-6 gap-y-7 lg:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
          <Section label="Running on this server" icon={StackIcon}>
            <Group>
              {running.length ? (
                running.map((w) => {
                  const project = s.projects.find((p) => p.id === w.projectId);
                  const row = (
                    <Row
                      icon={CubeIcon}
                      title={w.name}
                      subtitle={
                        <LabelRow>
                          <span className="truncate">
                            {w.serviceId ? (project?.name ?? "Service") : "System"}
                          </span>
                          <Badge>{w.kind}</Badge>
                        </LabelRow>
                      }
                      right={
                        <span
                          className="block max-w-32 truncate font-mono text-[11.5px] text-muted-foreground sm:max-w-64"
                          title={w.namespace}
                        >
                          {w.namespace}
                        </span>
                      }
                    />
                  );
                  return w.serviceId ? (
                    <Link
                      key={w.id}
                      to="/$team/$projectId/$serviceId"
                      params={{
                        team: currentSlug(),
                        ...serviceParams(w.serviceId),
                      }}
                      className="block transition-colors hover:bg-accent/60 focus-visible:bg-accent/60 focus-visible:outline-none"
                    >
                      {row}
                    </Link>
                  ) : (
                    <div key={w.id}>{row}</div>
                  );
                })
              ) : (
                <EmptyState
                  compact
                  title={off ? "Nothing is running here" : "No workloads yet"}
                  description={
                    off ? "Its workloads moved to other servers." : undefined
                  }
                />
              )}
            </Group>
          </Section>

          <div className="space-y-7">
            <Section label="Health checks" icon={HeartbeatIcon}>
              <Group>
                {n.conditions.map((cd) => {
                  const meta = CHECKS[cd.type] ?? {
                    label: cd.type,
                    healthy: "False" as const,
                  };
                  const ok = cd.status === meta.healthy;
                  const unknown = cd.status === "Unknown";
                  return (
                    <div key={cd.type} title={`${cd.type}=${cd.status}`}>
                      <Row
                        iconNode={
                          unknown ? (
                            <QuestionIcon
                              size={15}
                              className="text-warning"
                              aria-label="Unknown"
                            />
                          ) : ok ? (
                            <CheckCircleIcon
                              size={15}
                              weight="fill"
                              className="text-success"
                              aria-label="OK"
                            />
                          ) : (
                            <WarningCircleIcon
                              size={15}
                              weight="fill"
                              className="text-destructive"
                              aria-label="Problem"
                            />
                          )
                        }
                        title={meta.label}
                        subtitle={
                          !ok || unknown ? (
                            <span className={WRAP}>
                              {off ? "No data while offline" : cd.message}
                            </span>
                          ) : undefined
                        }
                      />
                    </div>
                  );
                })}
              </Group>
            </Section>
            <Section label="Details" icon={InfoIcon}>
              <Group>
                {serverRole(n) ? (
                  <DetailRow icon={IdentificationBadgeIcon} label="Role">
                    <ServerRole node={n} />
                  </DetailRow>
                ) : null}
                <DetailRow icon={MapPinIcon} label="Region">
                  <RegionName region={regionOf(n, c)} />
                  <button
                    type="button"
                    onClick={() => editRegion(n)}
                    className="shrink-0 text-[12px] font-medium text-primary hover:text-primary/80"
                  >
                    Change
                  </button>
                </DetailRow>
                <DetailRow icon={NetworkIcon} label="Internal IP">
                  <Mono>{n.internalIP}</Mono>
                </DetailRow>
                <DetailRow icon={GlobeSimpleIcon} label="Public IP">
                  {n.externalIP ? (
                    <Mono>{n.externalIP}</Mono>
                  ) : (
                    <span className="text-muted-foreground">None</span>
                  )}
                </DetailRow>
                <DetailRow icon={CpuIcon} label="Size">
                  <LabelRow>
                    {n.capacity.cpu} CPU<Badge>{n.capacity.memoryGi} GB</Badge>
                  </LabelRow>
                </DetailRow>
                {gpuText(n) ? (
                  <DetailRow icon={GraphicsCardIcon} label="GPU">
                    <span className="truncate" title={gpuText(n) ?? undefined}>
                      {gpuText(n)}
                    </span>
                  </DetailRow>
                ) : null}
                <DetailRow icon={DesktopIcon} label="OS">
                  <LabelRow className="justify-end">
                    {n.osImage}
                    <Badge>{n.arch}</Badge>
                  </LabelRow>
                </DetailRow>
                <DetailRow icon={PackageIcon} label="Runtime">
                  <Mono>
                    {n.containerRuntime.replace("containerd://", "containerd ")}
                  </Mono>
                </DetailRow>
                <DetailRow icon={CalendarBlankIcon} label="Joined">
                  {dateTime(n.createdAt)}
                </DetailRow>
              </Group>
            </Section>
            {n.gpuStatus ? (
              <GpuSection
                n={n}
                services={running
                  .map((w) => s.services.find((a) => a.id === w.serviceId))
                  .filter(
                    (a): a is NonNullable<typeof a> =>
                      !!a && (a.resources.gpu ?? 0) > 0,
                  )}
              />
            ) : null}
          </div>
        </div>

        {events.length ? (
          <Section label="Recent events" icon={ClockCounterClockwiseIcon}>
            <Group>
              <ActivityRows events={events.slice(0, 6)} />
            </Group>
          </Section>
        ) : null}
        {dialog}
      </div>
    </PageFrame>
  );
}

/** Lets a row's line wrap where it's a sentence, not a name. */
const WRAP = "whitespace-normal";

function Usage({
  label,
  used,
  total,
  unit,
  off,
  warnAt,
  badAt,
}: {
  label: string;
  used: number;
  total: number;
  unit: string;
  off: boolean;
  warnAt?: number;
  badAt?: number;
}) {
  const r = total ? Math.min(1, used / total) : 0;
  return (
    <StatTile
      label={label}
      value={off ? "—" : `${Math.round(r * 100)}%`}
      sub={off ? `${total} ${unit}` : `${+used.toFixed(1)} of ${total} ${unit}`}
    >
      <Meter
        value={off ? 0 : used}
        max={total}
        label={`${label} usage`}
        showLabel={false}
        warnAt={warnAt}
        badAt={badAt}
      />
    </StatTile>
  );
}

function Mono({ children }: { children: ReactNode }) {
  return <span className="truncate font-mono text-[12px]">{children}</span>;
}

/** A GPU server: its GPUs, who uses them, what's missing, and whether
 * regular services run on it too. */
function GpuSection({ n, services }: { n: ClusterServer; services: Application[] }) {
  const total = n.gpus ?? 0;
  const used = n.gpusUsed ?? 0;
  const regular = n.regularServices ?? !n.gpuDedicated;
  const reason = gpuReason(n);
  const usable = n.gpuStatus === "ready";
  const usedBy = services.length
    ? services.map((a) => a.name).join(", ")
    : "No service";
  return (
    <Section label="GPU" icon={GraphicsCardIcon}>
      <Group>
        <DetailRow icon={GraphicsCardIcon} label="Model">
          <span className="truncate" title={n.gpuModel ?? undefined}>
            {n.gpuModel ?? "NVIDIA GPU"}
          </span>
        </DetailRow>
        <DetailRow icon={StackIcon} label="GPUs">
          {total ? (
            <LabelRow className="justify-end">
              {total}
              <Badge>{used} in use</Badge>
              <Badge>{Math.max(0, total - used)} free</Badge>
            </LabelRow>
          ) : (
            "Not counted yet"
          )}
        </DetailRow>
        {n.gpuMemoryMib ? (
          <DetailRow icon={MemoryIcon} label="Memory">
            {`${Math.round(n.gpuMemoryMib / 1024)} GB each`}
          </DetailRow>
        ) : null}
        <DetailRow icon={WrenchIcon} label="Driver and toolkit">
          <span className="truncate">
            {n.gpuStatus === "no-driver"
              ? "Driver missing"
              : n.gpuStatus === "no-toolkit"
                ? "Container Toolkit missing"
                : n.gpuStatus === "no-runtime"
                  ? "Installed, but k3s needs a restart"
                  : "Installed"}
          </span>
        </DetailRow>
        <DetailRow icon={LinkSimpleIcon} label="Used by">
          <span className="truncate" title={usedBy}>
            {usedBy}
          </span>
        </DetailRow>
      </Group>
      {reason ? (
        <Callout
          tone={usable || n.gpuStatus === "starting" ? "info" : "warning"}
          title={
            n.gpuStatus === "starting"
              ? "Almost ready"
              : "This GPU can't be used yet"
          }
        >
          {reason}
        </Callout>
      ) : null}
      {n.gpuDetected ? (
        <Group>
          <Row
            icon={SquaresFourIcon}
            title={
              <span className={WRAP}>Run regular services on this server</span>
            }
            subtitle={
              regular
                ? "Any service can run here."
                : "Only GPU services start here."
            }
            right={
              <Switch
                ariaLabel="Run regular services on this server"
                checked={regular}
                onChange={(on) => void api.setServerRegularServices(n.id, on)}
              />
            }
          />
        </Group>
      ) : null}
    </Section>
  );
}
