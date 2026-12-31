import {
  ArrowDownRightIcon,
  ArrowUpRightIcon,
  ChartLineUpIcon,
  CpuIcon,
  GlobeSimpleIcon,
  PlugsConnectedIcon,
  TreeStructureIcon,
} from "@phosphor-icons/react";
import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { z } from "zod";
import { TimeSeriesChart } from "~/components/charts/Charts";
import { Card } from "~/components/pyo/AnalyticsCard";
import { PortAnalytics } from "~/components/pyo/PortAnalytics";
import { ServerMetrics } from "~/components/pyo/ServerMetrics";
import { ButtonLink } from "~/components/ui/Button";
import { MenuPath } from "~/components/ui/MenuPath";
import { Segmented } from "~/components/ui/Field";
import { StatTab } from "~/components/ui/Stat";
import { EmptyState, ErrorState, Skeleton } from "~/components/ui/Panel";
import { FilterChip } from "~/components/ui/FilterChip";
import { Group, Section } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { ObservabilityOff, useObservabilityOn } from "~/components/pyo/ObservabilityOff";
import { fetchAnalytics, type AnalyticsResponse } from "~/lib/pyo/backend";
import { compact, plural } from "~/lib/pyo/format";
import { gatewayPorts } from "~/lib/pyo/gatewayPorts";
import { countryName } from "~/lib/pyo/location";
import { useQuery } from "~/lib/pyo/query";
import { oneByHostname } from "~/lib/pyo/hosts";
import { servicesIn, clustersIn, currentTeam, projectsIn, usePyo } from "~/lib/pyo/store";
import type { TimeRange } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/observability/analytics")({
  validateSearch: z.object({
    project: z.string().optional(),
    site: z.string().optional(),
    range: z.enum(["1h", "24h", "7d", "30d"]).optional().catch(undefined),
    view: z.enum(["web", "server", "ports"]).optional().catch(undefined),
    cluster: z.string().optional(),
    service: z.string().optional(),
    port: z.string().regex(/^\d+\/(TCP|UDP)$/).optional().catch(undefined),
  }),
  head: () => ({ meta: seo({ title: "Analytics" }) }),
  component: AnalyticsPage,
});

/** "ID" -> 🇮🇩; unknown locations get a globe. */
const flag = (code: string) =>
  /^[A-Z]{2}$/.test(code)
    ? String.fromCodePoint(...[...code].map((c) => 0x1f1a5 + c.charCodeAt(0)))
    : "🌐";

const RANGE_LABEL: Record<TimeRange, string> = {
  "1h": "Last hour",
  "24h": "Last 24 hours",
  "7d": "Last 7 days",
  "30d": "Last 30 days",
};

/**
 * Three views of a team's services over time. Web analytics: every domain's
 * traffic, from ingress access logs; project and service links land here
 * pre-filtered. Server metrics: CPU and memory of servers and services, from the
 * agents' samples. Ports: connections to a service's public TCP and UDP ports,
 * from the gateway. Laid out like Vercel's: filters, one chart with metric
 * tabs, then lists.
 */
function AnalyticsPage() {
  const s = usePyo();
  const search = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  const view = search.view ?? "web";
  const allSites = servicesIn(s).flatMap((a) =>
    a.domains
      .filter((d) => d.status === "active")
      .map((d) => ({
        id: d.id,
        host: d.hostname,
        app: a.name,
        projectId: a.projectId,
        primary: d.primary,
        https: d.tls === "issued",
      })),
  );
  // Only projects that serve at least one website are worth filtering by.
  const projects = projectsIn(s).filter((p) =>
    allSites.some((x) => x.projectId === p.id),
  );
  const project = projects.some((p) => p.id === search.project)
    ? search.project!
    : "all";
  const sites = oneByHostname(
    project === "all"
      ? allSites
      : allSites.filter((x) => x.projectId === project),
  );
  const site = sites.some((x) => x.id === search.site) ? search.site! : "all";
  // Where the shown pages live, for full addresses on hover. Totals don't
  // keep the hostname, so only when one website is shown.
  const shown = site !== "all" ? sites.find((x) => x.id === site) : sites.length === 1 ? sites[0] : undefined;
  const origin = shown ? `${(shown.https ?? true) ? "https" : "http"}://${shown.host}` : "";
  // A full address: rows carry the site they came from, so one filter isn't
  // needed. Sites without a certificate answer on https too.
  const originFor = (host?: string) =>
    host
      ? `${(sites.find((x) => x.host === host)?.https ?? true) ? "https" : "http"}://${host}`
      : origin;
  // A path's or URL's requests in Logs, for the same website and range
  // (or the row's own website, when it names one).
  const logsFor = (q: string, status?: "5xx", host?: string) => {
    const on = site !== "all" ? site : sites.find((x) => x.host === host)?.id;
    return `/observability/logs?${new URLSearchParams({
      ...(on ? { site: on } : {}),
      range,
      ...(status ? { status } : {}),
      q,
    })}`;
  };
  const clusters = clustersIn(s);
  const cluster = clusters.some((c) => c.id === search.cluster)
    ? search.cluster!
    : "all";
  // Services with public ports through the gateway, one shown at a time.
  const portServices = servicesIn(s).filter((a) => gatewayPorts(a).length);
  const portService = portServices.find((a) => a.id === search.service) ?? portServices[0];
  const port = !search.service || search.service === portService?.id ? search.port : undefined;
  // Server metrics default to a day: they only go back 30 days, sampled each
  // minute. Ports do too, as on the service's Connections card.
  const defaultRange = view === "web" ? "7d" : "24h";
  const range: TimeRange = search.range ?? defaultRange;
  const setFilter = (next: {
    project?: string;
    site?: string;
    range?: TimeRange;
    view?: "web" | "server" | "ports";
    cluster?: string;
    service?: string;
    port?: string;
  }) =>
    void navigate({ search: (prev) => ({ ...prev, ...next }), replace: true });
  const filter = { team: s.currentTeamId, project, site, range };
  // Refreshed every 30s; the API also returns the previous period for the change badges.
  const on = useObservabilityOn();
  const q = useQuery(
    view === "web" && on ? JSON.stringify(filter) : "off",
    () =>
      view === "web" && on && allSites.length
        ? fetchAnalytics(filter)
        : Promise.resolve(null),
    { refreshMs: 30_000 },
  );

  const rangePicker = (
    <Segmented
      label="Time range"
      size="xs"
      className="shrink-0 sm:ml-auto"
      value={range}
      onChange={(r) => setFilter({ range: r })}
      options={(Object.keys(RANGE_LABEL) as TimeRange[]).map((r) => ({ value: r, label: r, ariaLabel: RANGE_LABEL[r], title: RANGE_LABEL[r] }))}
    />
  );
  const filtered =
    (view === "web"
      ? project !== "all" || site !== "all"
      : view === "server"
        ? cluster !== "all"
        : !!port || portService !== portServices[0]) || range !== defaultRange;
  const reset = filtered ? (
    <button
      type="button"
      onClick={() =>
        setFilter({
          project: undefined,
          site: undefined,
          cluster: undefined,
          service: undefined,
          port: undefined,
          range: undefined,
        })
      }
      className="ml-1 text-[12px] text-muted-foreground transition-colors hover:text-foreground"
    >
      Clear
    </button>
  ) : null;
  const viewSwitch = (
    <Segmented
      label="Analytics view"
      size="xs"
      value={view}
      onChange={(v) =>
        setFilter({
          view: v === "web" ? undefined : v,
          range: undefined,
        })
      }
      options={[
        {
          value: "web",
          label: (
            <span className="inline-flex items-center gap-1.5">
              <GlobeSimpleIcon size={12} /> Traffic
            </span>
          ),
        },
        {
          value: "server",
          label: (
            <span className="inline-flex items-center gap-1.5">
              <CpuIcon size={12} /> Servers
            </span>
          ),
        },
        {
          value: "ports",
          label: (
            <span className="inline-flex items-center gap-1.5">
              <PlugsConnectedIcon size={12} /> Ports
            </span>
          ),
        },
      ]}
    />
  );
  const bar = (controls: ReactNode) => (
    <div className="flex flex-wrap items-center gap-1.5">
      {viewSwitch}
      {controls}
      {reset}
      {rangePicker}
    </div>
  );

  if (!on)
    return (
      <Group>
        <ObservabilityOff />
      </Group>
    );
  return (
    <div className="space-y-7">
      {view === "server" ? (
        <>
          {bar(
            // The cluster picker, also with one cluster, so the bar looks
            // the same however many there are.
            clusters.length ? (
              <FilterChip
                icon={TreeStructureIcon}
                label={clusters.find((c) => c.id === cluster)?.name ?? "All clusters"}
                active={cluster !== "all"}
                menuLabel="Cluster"
                items={[{ value: "all", label: "All clusters" }, ...clusters.map((c) => ({ value: c.id, label: c.name }))]}
                value={cluster}
                onChange={(v) => setFilter({ cluster: v === "all" ? undefined : v })}
              />
            ) : null,
          )}
          <ServerMetrics
            team={s.currentTeamId}
            cluster={cluster}
            range={range}
          />
        </>
      ) : view === "ports" && portService ? (
        <PortAnalytics
          services={portServices.map((a) => ({
            value: a.id,
            // Two projects can each have a service of the same name.
            label: portServices.some((b) => b !== a && b.name === a.name)
              ? `${a.name} (${projectsIn(s).find((p) => p.id === a.projectId)?.name})`
              : a.name,
          }))}
          app={portService}
          port={port}
          range={range}
          onFilter={setFilter}
          bar={bar}
        />
      ) : view === "ports" || !allSites.length ? (
        <>
          <div className="flex">{viewSwitch}</div>
          <Group>
            <EmptyState
              icon={ChartLineUpIcon}
              title={view === "ports" ? "No public ports to analyze yet" : "No websites to analyze yet"}
              description={view === "ports" ? "Add a public TCP or UDP port to a service." : "Add a domain to a service."}
              action={
                <ButtonLink href="/projects" size="sm">
                  Go to projects
                </ButtonLink>
              }
            />
          </Group>
        </>
      ) : (
        <>
          {bar(
            <>
              {projects.length > 1 ? (
                <FilterChip
                  icon={ProjectIcon}
                  label={projects.find((p) => p.id === project)?.name ?? "All projects"}
                  active={project !== "all"}
                  menuLabel="Project"
                  items={[{ value: "all", label: "All projects" }, ...projects.map((p) => ({ value: p.id, label: p.name }))]}
                  value={project}
                  onChange={(v) => setFilter({ project: v === "all" ? undefined : v, site: undefined })}
                />
              ) : null}
              <FilterChip
                icon={GlobeSimpleIcon}
                label={sites.find((x) => x.id === site)?.host ?? `All websites (${sites.length})`}
                active={site !== "all"}
                menuLabel="Website"
                items={[{ value: "all", label: `All websites (${sites.length})` }, ...sites.map((x) => ({ value: x.id, label: x.host }))]}
                value={site}
                onChange={(v) => setFilter({ site: v === "all" ? undefined : v })}
              />
            </>,
          )}

          {q.status === "loading" ? (
            <div className="space-y-4" aria-busy aria-label="Loading analytics">
              <Skeleton className="h-[380px] rounded-xl" />
              <div className="grid gap-4 lg:grid-cols-2">
                {[0, 1, 2, 3].map((i) => (
                  <Skeleton key={i} className="h-72 rounded-xl" />
                ))}
              </div>
            </div>
          ) : q.status === "error" ? (
            <Group>
              <ErrorState
                title="Couldn't load analytics"
                description={q.error}
                onRetry={q.retry}
              />
            </Group>
          ) : q.data ? (
            <Loaded
              data={q.data}
              origin={origin}
              originFor={originFor}
              logsFor={logsFor}
              ipMode={currentTeam(s)?.observability?.ipMode ?? q.data.summary.ipMode}
            />
          ) : null}
        </>
      )}
    </div>
  );
}

type MetricId = "visitors" | "pageviews" | "requests" | "p95";

function Loaded({
  data,
  origin,
  originFor,
  logsFor,
  ipMode,
}: {
  data: AnalyticsResponse;
  origin: string;
  originFor: (host?: string) => string;
  logsFor: (q: string, status?: "5xx", host?: string) => string;
  /** What the team keeps of IP addresses, as its settings say now. */
  ipMode?: "none" | "anonymized" | "full";
}) {
  const now = data;
  const prev = { summary: data.previous };
  if (!data.summary.requests)
    return (
      <Group>
        <EmptyState
          icon={ChartLineUpIcon}
          title="No traffic in this range yet"
          description="Shown within two minutes."
        />
      </Group>
    );
  const [metric, setMetric] = useState<MetricId>("visitors");
  const a = now.summary;
  const metrics: {
    id: MetricId;
    /** Its name in words, for the chart. */
    name: string;
    label: ReactNode;
    value: string;
    change: number;
    lowerIsBetter?: boolean;
    values: number[];
    format: (v: number) => string;
  }[] = [
    {
      id: "visitors",
      name: "Visitors",
      label: (
        <span title="Estimated from IP and browser per day, not exact people.">
          Visitors
        </span>
      ),
      value: compact(a.estimatedVisitors),
      change: change(a.estimatedVisitors, prev.summary.estimatedVisitors),
      values: now.series.map((p) => p.visitors),
      format: compact,
    },
    {
      id: "pageviews",
      name: "Page views",
      label: "Page views",
      value: compact(a.pageviews),
      change: change(a.pageviews, prev.summary.pageviews),
      values: now.series.map((p) => p.pageviews),
      format: compact,
    },
    {
      id: "requests",
      name: "Requests",
      label: "Requests",
      value: compact(a.requests),
      change: change(a.requests, prev.summary.requests),
      values: now.series.map((p) => p.requests),
      format: compact,
    },
    {
      id: "p95",
      name: "p95",
      label: (
        <span title="95 of 100 requests were answered within this time.">
          p95
        </span>
      ),
      value: ms(a.latency.p95),
      change: change(a.latency.p95, prev.summary.latency?.p95 ?? 0),
      lowerIsBetter: true,
      values: now.series.map((p) => p.p95),
      format: ms,
    },
  ];
  const current = metrics.find((m) => m.id === metric)!;

  // Path view folds full URLs (with query strings) into their path. Pages
  // count views: visitors can't be summed across URLs without double counting.
  const paths = Object.values(
    a.pages.reduce<
      Record<string, { key: string; label: string; value: number; host: string }>
    >((acc, p) => {
      acc[p.path] = {
        key: p.path,
        label: p.path,
        value: (acc[p.path]?.value ?? 0) + p.views,
        host: acc[p.path]?.host || p.host,
      };
      return acc;
    }, {}),
  ).sort((x, y) => y.value - x.value);

  return (
    <>
      <Section>
        <section aria-label="Traffic" className="overflow-hidden rounded-xl border border-frame-border bg-muted">
          <div
            role="tablist"
            aria-label="Metric"
            className="grid grid-cols-2 border-b border-divider sm:grid-cols-4"
          >
            {metrics.map((m) => {
              const on = m.id === metric;
              const good = m.lowerIsBetter ? m.change <= 0 : m.change >= 0;
              return (
                <StatTab
                  key={m.id}
                  selected={on}
                  onSelect={() => setMetric(m.id)}
                  className="border-divider odd:border-r max-sm:[&:nth-child(-n+2)]:border-b sm:border-r sm:last:border-r-0"
                  label={m.label}
                  value={m.value}
                  beside={
                    Number.isFinite(m.change) ? (
                      <span
                        title="Compared with the previous period"
                        className={`inline-flex items-center gap-0.5 rounded-full px-1.5 py-0.5 text-[11px] font-medium tabular-nums ${
                          Math.abs(m.change) < 0.005
                            ? "bg-foreground/[0.06] text-muted-foreground"
                            : good
                              ? "bg-success/12 text-success"
                              : "bg-destructive/12 text-destructive"
                        }`}
                      >
                        {Math.abs(m.change) < 0.005 ? null : m.change > 0 ? (
                          <ArrowUpRightIcon size={10} weight="bold" />
                        ) : (
                          <ArrowDownRightIcon size={10} weight="bold" />
                        )}
                        {Math.abs(m.change * 100).toFixed(0)}%
                      </span>
                    ) : null
                  }
                />
              );
            })}
          </div>
          <div className="px-3 pb-3 pt-5 sm:px-5">
            <TimeSeriesChart
              label={`${current.name} over time`}
              area
              times={now.series.map((p) => p.at)}
              series={[
                {
                  key: current.id,
                  label: current.name,
                  color: "var(--series-1)",
                  values: current.values,
                },
              ]}
              format={current.format}
              height={240}
            />
          </div>
          <StatusBar codes={a.statusCodes} />
        </section>
      </Section>

      <div className="grid gap-2 md:grid-cols-2 xl:grid-cols-3">
        <Card
          title="Paths"
          summary={`${compact(a.pageviews)} views across ${plural(paths.length, "path")}`}
          column="Views"
          mono
          note="Query strings are kept, with sensitive values redacted."
          rows={paths.map((p) => {
            const urls = a.pages.filter((u) => u.path === p.key);
            const variants = urls.length > 1 || (urls[0] && urls[0].url !== p.key);
            // The same URL on several websites would read as the same row
            // twice, so each says which website it's on.
            const hosts = new Set(urls.map((u) => u.host)).size > 1;
            return {
              ...p,
              text: p.key,
              tip: hosts ? undefined : originFor(p.host) + p.key,
              // Its full URLs, when there's more than the path itself.
              // Without them the path leads to its requests.
              href: variants ? undefined : logsFor(p.key),
              children: variants
                ? urls.map((u) => ({
                    key: `${u.host} ${u.url}`,
                    label: (
                      <>
                        {hosts ? <span className="text-muted-foreground">{u.host}</span> : null}
                        <UrlLabel url={u.url} />
                      </>
                    ),
                    text: hosts ? u.host + u.url : u.url,
                    tip: originFor(u.host) + u.url,
                    value: u.views,
                    href: logsFor(u.url, undefined, hosts ? u.host : undefined),
                  }))
                : undefined,
            };
          })}
        />
        <Card
          title="Errors"
          summary={
            a.errorPaths?.length
              ? `${compact(a.errorPaths.reduce((n, p) => n + p.errors, 0))} server errors on ${plural(a.errorPaths.length, "path")}`
              : "Requests answered with a server error"
          }
          column="5xx"
          mono
          empty="No server errors"
          rows={(a.errorPaths ?? []).map((p) => ({
            key: p.path,
            label: p.path,
            text: p.path,
            tip: originFor(p.host) + p.path,
            value: p.errors,
            href: logsFor(p.path, "5xx"),
          }))}
        />
        <Card
          title="Referrers"
          summary={`Views from ${plural(a.referrers.length, "source")}`}
          column="Views"
          rows={a.referrers.map((r) => ({ key: r.source, label: r.source, value: r.views }))}
        />
        <Card
          title="Locations"
          summary={`Requests from ${plural(a.countries.length, "country", "countries")}`}
          column="Requests"
          rows={a.countries.map((c) => {
            const name = c.code === "??" ? "Unknown" : countryName(c.code);
            return { key: c.code, label: `${flag(c.code)} ${name}`, text: name, value: c.requests };
          })}
        />
        <Card
          title="Browsers"
          summary={`Views across ${plural(a.browsers.length, "browser")}`}
          column="Views"
          rows={a.browsers.map((d) => ({ key: d.label, label: d.label, value: d.views }))}
        />
        <Card
          title="Operating systems"
          summary={`Views across ${plural(a.operatingSystems?.length ?? 0, "operating system")}`}
          column="Views"
          rows={(a.operatingSystems ?? []).map((d) => ({ key: d.label, label: d.label, value: d.views }))}
        />
        <Card
          title="Devices"
          summary={`Views across ${plural(a.devices.length, "device type")}`}
          column="Views"
          rows={a.devices.map((d) => ({ key: d.label, label: d.label, value: d.views }))}
        />
        <Card
          title="User agents"
          summary={`Requests from ${plural(a.userAgents?.length ?? 0, "user agent")}`}
          column="Requests"
          mono
          rows={(a.userAgents ?? []).map((u) => ({ key: u.label, label: u.label, text: u.label, tip: u.label, value: u.requests }))}
        />
        <Card
          title="IPs"
          summary={
            ipMode === "anonymized"
              ? "Addresses with the last part removed"
              : ipMode === "full"
                ? `Requests from ${plural(a.ips?.length ?? 0, "address", "addresses")}`
                : "IP addresses aren't stored"
          }
          column="Requests"
          mono
          empty={
            ipMode === "none" ? (
              <span>
                Choose to store them in{" "}
                <MenuPath steps={["Settings", "Observability", "IP addresses"]} />.
              </span>
            ) : undefined
          }
          rows={(a.ips ?? []).map((p) => ({ key: p.ip, label: p.ip, text: p.ip, tip: p.ip, value: p.requests }))}
        />
      </div>
    </>
  );
}

/** A response time: milliseconds, or seconds from one second up. */
const ms = (v: number) => (v >= 1000 ? `${(v / 1000).toFixed(1)} s` : `${Math.round(v)} ms`);

/** Relative change against the previous period; NaN when there's nothing to compare. */
const change = (now: number, before: number) =>
  before ? (now - before) / before : Number.NaN;

const STATUS_TONE: Record<string, string> = {
  "2xx": "bg-success",
  "3xx": "bg-muted-foreground/50",
  "4xx": "bg-warning",
  "5xx": "bg-destructive",
};

/** Requests by status class for the range: a dot and a count each. */
function StatusBar({ codes }: { codes: AnalyticsResponse["summary"]["statusCodes"] }) {
  const total = codes.reduce((n, c) => n + c.count, 0);
  if (!total) return null;
  return (
    <div className="border-t border-divider px-4 py-3 sm:px-6">
      <div className="flex flex-wrap gap-x-4 gap-y-1 text-[12px] text-muted-foreground">
        {codes.map((c) => (
          <span key={c.code} className="inline-flex items-center gap-1.5">
            <span className={`size-1.5 rounded-full ${STATUS_TONE[c.code]}`} aria-hidden />
            {c.code}
            <span className="tabular-nums text-foreground">{compact(c.count)}</span>
          </span>
        ))}
      </div>
    </div>
  );
}

function Redacted() {
  return (
    <span className="rounded bg-muted px-1 font-sans text-[10.5px] text-muted-foreground">
      redacted
    </span>
  );
}

/** A URL with its query string dimmed and redacted values marked. */
function UrlLabel({ url }: { url: string }) {
  const [path, query] = url.split("?");
  return (
    <>
      {path}
      {query ? (
        <span className="text-muted-foreground">
          ?
          {query.split("&").map((kv, i) => (
            <span key={kv}>
              {i ? "&" : ""}
              {kv.includes("[redacted]") ? (
                <>
                  {kv.split("=")[0]}=<Redacted />
                </>
              ) : (
                kv
              )}
            </span>
          ))}
        </span>
      ) : null}
    </>
  );
}
