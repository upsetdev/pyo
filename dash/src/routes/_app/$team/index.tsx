import { shownPath } from "~/lib/pyo/hosts";
import { createFileRoute, Link } from "@tanstack/react-router";
import { AppLink } from "~/components/ui/AppLink";
import { Layered } from "~/components/ui/Layered";
import { currentSlug } from "~/lib/pyo/paths";
import { parseLocation } from "~/lib/pyo/location";
import { Flag } from "~/components/ui/Flag";
import {
  ArrowRightIcon,
  ChartLineUpIcon,
  CheckIcon,
  FolderSimpleIcon,
  GlobeSimpleIcon,
  HardDrivesIcon,
  InfoIcon,
  MagnifyingGlassIcon,
  PlusIcon,
  RocketLaunchIcon,
  StackIcon,
} from "@phosphor-icons/react";
import { Footnotes, Group, GroupedPage, Row, Section, Stat } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { useState } from "react";
import { deployStatus } from "~/components/pyo/lists";
import { FirstRunChecklist } from "~/components/pyo/FirstRunChecklist";
import { RemoteAccessNote } from "~/components/pyo/RemoteAccess";
import { DomainStatus } from "~/components/pyo/DomainState";
import {
  ClusterStatusBadge,
  NodeStatusBadge,
  Dot,
} from "~/components/ui/Badge";
import { Button, ButtonLink } from "~/components/ui/Button";
import { Page, Skeleton } from "~/components/ui/Panel";
import { SearchInput } from "~/components/ui/Table";
import { Sparkline } from "~/components/charts/Charts";
import { projectSubtitle } from "~/components/pyo/ProjectCard";
import {
  fetchAnalytics,
  fetchMetrics,
  type MetricsEntity,
} from "~/lib/pyo/backend";
import { useQuery } from "~/lib/pyo/query";
import { compact, cpu, mem, pct, plural, timeAgo } from "~/lib/pyo/format";
import {
  buildersIn,
  servicesIn,
  clustersIn,
  clusterSummary,
  currentTeam,
  deploymentPath,
  deploymentsWhere,
  projectParams,
  projectsIn,
  projectStats,
  servicePath,
  usePyo,
} from "~/lib/pyo/store";
import { seo } from "~/lib/seo";
import type { Builder, Cluster } from "~/lib/pyo/types";

export const Route = createFileRoute("/_app/$team/")({
  head: () => ({ meta: seo({ title: "Overview" }) }),
  component: OverviewPage,
});

// The overview answers three questions, in order: is anything broken, how are
// my projects doing, and what shipped recently. Everything else is a click away.

function OverviewPage() {
  const s = usePyo();
  const ws = currentTeam(s);
  const [query, setQuery] = useState("");
  if (!ws) return null;

  const apps = servicesIn(s);
  const clusters = clustersIn(s);
  const projects = projectsIn(s)
    .map((p) => ({ p, st: projectStats(s, p) }))
    .sort((a, b) => b.st.lastActivity - a.st.lastActivity);
  // The most recently active ones; the Projects page has the rest. A search
  // looks through all of them.
  const ql = query.trim().toLowerCase();
  const shown = ql
    ? projects.filter(
        ({ p, st }) =>
          p.name.toLowerCase().includes(ql) ||
          p.namespace.includes(ql) ||
          projectSubtitle(st).toLowerCase().includes(ql),
      )
    : projects.slice(0, 12);
  const deployments = deploymentsWhere(s, { teamId: ws.id }).slice(0, 5);
  // Newest first, like the deployments beside them.
  const domains = apps
    .flatMap((a) => a.domains.map((d) => ({ d, a })))
    .sort((x, y) => y.d.createdAt - x.d.createdAt);

  if (!projects.length)
    return (
      <Page width="max-w-3xl">
        <RemoteAccessNote />
        <GetStarted
          name={ws.name}
          server={
            clusters.find((c) => c.id === ws.defaultClusterId) ?? clusters[0]
          }
          builder={buildersIn(s).find((b) => b.status !== "removing")}
        />
      </Page>
    );

  const running = apps.filter((a) => a.status === "running").length;
  const lastDeploy = deployments[0];
  const nodes = clusters
    .map((c) => clusterSummary(s, c))
    .reduce(
      (a, x) => ({ total: a.total + x.servers, ready: a.ready + x.readyServers }),
      { total: 0, ready: 0 },
    );

  const viewAll = (href: string, label: string) => (
    <AppLink href={href} className="block transition-colors hover:bg-accent/40">
      <Row icon={ArrowRightIcon} title={<span className="text-muted-foreground">{label}</span>} />
    </AppLink>
  );
  return (
    <GroupedPage
      wide
      title={ws.name}
      actions={
        <ButtonLink href="/projects/new" size="xs" variant="secondary">
          <PlusIcon size={12} weight="bold" /> New project
        </ButtonLink>
      }
    >
      <RemoteAccessNote />
      <FirstRunChecklist s={s} />

      <div className="grid gap-3 sm:grid-cols-3">
        <Stat
          icon={StackIcon}
          value={`${running} of ${apps.length}`}
          label={apps.length === 1 ? "service running" : "services running"}
          tone={<Dot tone={running < apps.length ? "warning" : "success"} />}
        />
        <Stat
          icon={HardDrivesIcon}
          value={`${nodes.ready} of ${nodes.total}`}
          label={nodes.total === 1 ? "server online" : "servers online"}
          tone={<Dot tone={nodes.ready < nodes.total ? "warning" : "success"} />}
        />
        <Stat
          icon={RocketLaunchIcon}
          value={lastDeploy ? timeAgo(lastDeploy.createdAt) : "None yet"}
          label={
            lastDeploy
              ? `Last deploy · ${apps.find((a) => a.id === lastDeploy.serviceId)?.name ?? "deleted service"}`
              : "Last deploy"
          }
        />
      </div>

      <div className="grid items-start gap-7 lg:grid-cols-[minmax(0,1fr)_340px]">
        <div className="min-w-0 space-y-7">
      <Section
        label={`Projects · ${projects.length}`}
        icon={FolderSimpleIcon}
        actions={
          projects.length > 1 ? (
            <SearchInput
              value={query}
              onChange={setQuery}
              placeholder="Search"
              shortcut="/"
              label="Search projects"
              className="w-44"
            />
          ) : null
        }
      >
        <Group>
          {shown.length ? (
            shown.map(({ p, st }) => (
              <Link
                key={p.id}
                to="/$team/$projectId"
                params={{ team: currentSlug(), ...projectParams(p.id) }}
                className="block transition-colors hover:bg-accent/40"
              >
                <Row
                  iconNode={<ProjectIcon size={15} />}
                  title={p.name}
                  subtitle={`${projectSubtitle(st)}${st.apps.length ? ` · ${plural(st.apps.length, "service")}` : ""}`}
                  right={
                    st.apps.length ? (
                      <span className="inline-flex items-center gap-1.5 text-[12px] text-muted-foreground">
                        <Dot
                          tone={
                            st.failing
                              ? "danger"
                              : st.running === st.apps.length
                                ? "success"
                                : st.deploying
                                  ? "progress"
                                  : "warning"
                          }
                        />
                        {st.running === st.apps.length
                          ? "All running"
                          : st.failing
                            ? `${st.failing} failing`
                            : `${st.running} running`}
                      </span>
                    ) : null
                  }
                />
              </Link>
            ))
          ) : (
            <Row
              icon={ql ? MagnifyingGlassIcon : FolderSimpleIcon}
              title={ql ? `No projects match “${query.trim()}”` : "No projects yet"}
              right={
                ql ? (
                  <Button size="xs" variant="secondary" onClick={() => setQuery("")}>
                    Clear
                  </Button>
                ) : null
              }
            />
          )}
          {!ql && projects.length > shown.length ? viewAll("/projects", `View all ${projects.length} projects`) : null}
        </Group>
      </Section>

        </div>
        <aside className="min-w-0 space-y-7">
      <Section label="Recent deployments" icon={RocketLaunchIcon}>
        <Group>
          {deployments.length ? (
            deployments.map((d) => {
              const app = apps.find((a) => a.id === d.serviceId);
              const status = deployStatus(d.status);
              const ref = d.source.type === "git" ? d.source.branch : d.revisionLabel;
              return (
                <AppLink key={d.id} href={deploymentPath(d.id)} className="block transition-colors hover:bg-accent/40">
                  <Row
                    iconNode={<Dot tone={status.tone} className="h-2 w-2" />}
                    title={app?.name ?? "Deleted service"}
                    subtitle={
                      <>
                        <span className={status.tone === "danger" ? "text-destructive" : ""}>{status.label}</span>
                        {ref ? ` · ${ref}` : ""}
                      </>
                    }
                    right={<span className="text-[12px] text-muted-foreground">{timeAgo(d.createdAt)}</span>}
                  />
                </AppLink>
              );
            })
          ) : (
            <Row icon={RocketLaunchIcon} title="No deployments yet" />
          )}
        </Group>
      </Section>

      {domains.length ? (
        <Section label={`Domains · ${domains.length}`} icon={GlobeSimpleIcon}>
          <Group>
            {domains.slice(0, 5).map(({ d, a }) => (
              <AppLink
                key={`${a.id}:${d.id}`}
                href={servicePath(a.id, "domains")}
                className="block transition-colors hover:bg-accent/40"
              >
                <Row
                  icon={GlobeSimpleIcon}
                  title={<span className="font-mono text-[12.5px]">{shownPath(d)}</span>}
                  subtitle={a.name}
                  right={
                    <span className="text-[12px]">
                      <DomainStatus d={d} certs={s.certificates} notDeployed={!a.currentDeploymentId} />
                    </span>
                  }
                />
              </AppLink>
            ))}
            {domains.length > 5 ? viewAll("/domains", `View all ${domains.length} domains`) : null}
          </Group>
        </Section>
      ) : null}

      {clusters.map((c) => {
        const servers = s.servers.filter((n) => n.clusterId === c.id);
        return (
          <Section key={c.id} label={c.name} icon={HardDrivesIcon} actions={<ClusterStatusBadge status={c.status} />}>
            <Group>
              {servers.length ? (
                servers.map((n) => (
                  <Link
                    key={n.id}
                    to="/$team/clusters/$clusterId/$serverId"
                    params={{ team: currentSlug(), clusterId: c.name, serverId: n.name }}
                    className="block transition-colors hover:bg-accent/40"
                  >
                    <Row
                      iconNode={<Flag country={parseLocation(n.location ?? c.location).country} size={16} />}
                      bareIcon
                      title={n.name}
                      subtitle={n.location ?? c.location ?? undefined}
                      right={
                        <span className="text-[12px]">
                          <NodeStatusBadge status={n.status} schedulable={n.schedulable} maintenance={n.maintenance} />
                        </span>
                      }
                    />
                  </Link>
                ))
              ) : (
                <Row icon={HardDrivesIcon} title="No servers yet" />
              )}
            </Group>
          </Section>
        );
      })}

        </aside>
      </div>

      {s.observabilitySettings.enabled ? (
        <Pulse team={ws.id} hasSites={apps.some((a) => a.domains.some((d) => d.status === "active"))} />
      ) : null}
    </GroupedPage>
  );
}

/** A glance at traffic and load, each linking to its analytics view. */
function Pulse({ team, hasSites }: { team: string; hasSites: boolean }) {
  const web = useQuery(
    `pulse-web:${team}:${hasSites}`,
    () =>
      hasSites
        ? fetchAnalytics({ team, project: "all", site: "all", range: "7d" })
        : Promise.resolve(null),
    { refreshMs: 60_000 },
  );
  const srv = useQuery(
    `pulse-srv:${team}`,
    () => fetchMetrics({ team, cluster: "all", range: "24h" }),
    { refreshMs: 60_000 },
  );
  const w = web.status === "success" ? web.data : null;
  const m = srv.status === "success" ? srv.data : null;
  // Totals over servers; null where none reported (a gap).
  const sumOver = (pick: (n: MetricsEntity) => (number | null)[]) =>
    m
      ? m.times.map((_, i) => {
          const vs = m.servers
            .map((n) => pick(n)[i])
            .filter((v): v is number => v != null);
          return vs.length ? vs.reduce((a, v) => a + v, 0) : null;
        })
      : [];
  const cpuCap = m?.servers.reduce((a, n) => a + n.cpuCapacity, 0) ?? 0;
  const memCap = m?.servers.reduce((a, n) => a + n.memoryCapacityMi, 0) ?? 0;
  const cpuSeries = sumOver((n) => n.cpu).map((v) =>
    v == null ? null : cpuCap ? v / cpuCap : 0,
  );
  const memSeries = sumOver((n) => n.memoryMi).map((v) =>
    v == null ? null : memCap ? v / memCap : 0,
  );
  // A share's scale fits its peak (as the usage charts do), so 8% isn't flat.
  const shareTop = (v: (number | null)[]) => {
    const peak = Math.max(0, ...v.filter((x): x is number => x != null));
    return [0.04, 0.08, 0.2, 0.4, 0.6, 0.8].find((x) => peak <= x * 0.9) ?? 1;
  };
  const lastOf = (v: (number | null)[]) => {
    for (let i = v.length - 1; i >= 0; i--)
      if (v[i] != null) return v[i] as number;
    return 0;
  };
  const change = (now: number, before: number) =>
    before > 0 ? (now - before) / before : NaN;

  const tiles: {
    label: string;
    period: string;
    value: string;
    sub?: string;
    trend?: number;
    values: (number | null)[];
    server: boolean;
    loading: boolean;
  }[] = [
    {
      label: "Visitors",
      period: "7 days",
      value: w
        ? compact(w.summary.estimatedVisitors)
        : hasSites
          ? "–"
          : "No sites",
      trend: w
        ? change(w.summary.estimatedVisitors, w.previous.estimatedVisitors)
        : undefined,
      values: w?.series.map((p) => p.visitors) ?? [],
      server: false,
      loading: hasSites && web.status === "loading",
    },
    {
      label: "Requests",
      period: "7 days",
      value: w ? compact(w.summary.requests) : "–",
      sub: w ? `${pct(w.summary.errorRate, 1)} server errors` : undefined,
      values: w?.series.map((p) => p.requests) ?? [],
      server: false,
      loading: hasSites && web.status === "loading",
    },
    {
      label: "CPU",
      period: "24 hours",
      value: m?.times.length ? pct(lastOf(cpuSeries)) : "–",
      sub: m?.times.length ? `of ${cpu(cpuCap * 1000)}` : undefined,
      values: cpuSeries,
      server: true,
      loading: srv.status === "loading",
    },
    {
      label: "Memory",
      period: "24 hours",
      value: m?.times.length ? pct(lastOf(memSeries)) : "–",
      sub: m?.times.length ? `of ${mem(memCap)}` : undefined,
      values: memSeries,
      server: true,
      loading: srv.status === "loading",
    },
  ];

  return (
    <Section
      label="Analytics"
      icon={ChartLineUpIcon}
      actions={
        <AppLink href="/observability/analytics" className="text-[12px] text-muted-foreground hover:text-foreground">
          View analytics
        </AppLink>
      }
    >
      <div className="grid grid-cols-2 overflow-hidden rounded-xl bg-muted lg:grid-cols-4">
        {tiles.map((t, i) => (
          <Link
            key={t.label}
            to="/$team/observability/analytics"
            params={{ team: currentSlug() }}
            search={t.server ? { view: "server" } : {}}
            className={`group flex min-w-0 flex-col gap-2 overflow-hidden border-divider px-4 py-4 transition-colors hover:bg-accent/40 ${i % 2 === 0 ? "border-r" : ""} ${i < 2 ? "border-b lg:border-b-0" : ""} lg:border-r lg:last:border-r-0`}
          >
            <span className="flex items-baseline justify-between gap-2 text-[12.5px]">
              <span className="font-medium text-muted-foreground">
                {t.label}
              </span>
              <span className="text-[11.5px] text-muted-foreground/80">
                {t.period}
              </span>
            </span>
            {t.loading ? (
              <Skeleton className="h-7 w-20" />
            ) : (
              <span className="flex flex-wrap items-baseline gap-x-2">
                <span className="text-[22px] font-semibold tabular-nums tracking-tight">
                  {t.value}
                </span>
                {t.trend !== undefined && Number.isFinite(t.trend) ? (
                  <span
                    className={`text-[11.5px] font-medium tabular-nums ${Math.abs(t.trend) < 0.005 ? "text-muted-foreground" : t.trend > 0 ? "text-success" : "text-destructive"}`}
                  >
                    {t.trend > 0 ? "+" : ""}
                    {Math.round(t.trend * 100)}%
                  </span>
                ) : null}
                {t.sub ? (
                  <span className="text-[12px] tabular-nums text-muted-foreground">
                    {t.sub}
                  </span>
                ) : null}
              </span>
            )}
            <span className="block h-7">
              {t.values.length > 1 ? (
                <Sparkline
                  values={t.values}
                  width={240}
                  height={28}
                  fill
                  label={`${t.label} trend`}
                  domain={t.server ? [0, shareTop(t.values)] : undefined}
                />
              ) : null}
            </span>
          </Link>
        ))}
      </div>
      <Footnotes items={[{ icon: InfoIcon, text: "Traffic over the last 7 days, usage over 24 hours." }]} />
    </Section>
  );
}

function GetStarted({
  name,
  server,
  builder,
}: {
  name: string;
  server?: Cluster;
  builder?: Builder;
}) {
  const steps = [
    {
      title: "Server",
      body: server ? server.name : "Where your services run.",
      done: !!server,
      action: server ? null : (
        <ButtonLink href="/clusters/new" size="sm">
          Connect a server
        </ButtonLink>
      ),
    },
    {
      title: "Builder",
      body: builder
        ? builder.status === "ready"
          ? builder.name
          : `Starting ${builder.name}…`
        : "Turns your code into an image.",
      done: builder?.status === "ready",
      action: builder ? null : (
        <ButtonLink href="/builders/new" size="sm" variant="secondary">
          Add builder
        </ButtonLink>
      ),
    },
    {
      title: "Deploy something",
      body: "From a template, Git or an image.",
      done: false,
      action: (
        <ButtonLink href="/deploy/new" size="sm">
          New deploy
        </ButtonLink>
      ),
    },
  ];
  return (
    <div className="py-6">
      <h1 className="text-[24px] font-semibold tracking-tight">
        Welcome to {name}
      </h1>
      <p className="mt-1.5 text-[14px] text-muted-foreground">
        Your first deploy.
      </p>
      <div className="mt-8">
        <Layered>
          <ol className="list-rows">
            {steps.map((st, i) => (
              <li
                key={st.title}
                className="flex flex-wrap items-center gap-4 px-5 py-4"
              >
                <span
                  className={`flex h-6 w-6 shrink-0 items-center justify-center rounded-full text-[11.5px] font-semibold ${st.done ? "bg-success/15 text-success" : "bg-secondary text-muted-foreground"}`}
                >
                  {st.done ? (
                    <CheckIcon size={12} weight="bold" aria-label="Done" />
                  ) : (
                    i + 1
                  )}
                </span>
                <div className="min-w-0 flex-1">
                  <p className="text-[14px] font-medium">{st.title}</p>
                  <p className="text-[13px] text-muted-foreground">{st.body}</p>
                </div>
                {st.action}
              </li>
            ))}
          </ol>
        </Layered>
      </div>
    </div>
  );
}
