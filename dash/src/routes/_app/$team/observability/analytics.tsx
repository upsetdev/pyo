import { AppLink } from "~/components/ui/AppLink";
import {
  ArrowDownRightIcon,
  ArrowUpRightIcon,
  ChartLineUpIcon,
  CpuIcon,
  GlobeSimpleIcon,
  TreeStructureIcon,
  CaretRightIcon,
  CornersOutIcon,
  CheckIcon,
  CopyIcon,
} from "@phosphor-icons/react";
import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { z } from "zod";
import { TimeSeriesChart } from "~/components/charts/Charts";
import { ServerMetrics } from "~/components/pyo/ServerMetrics";
import { Badge } from "~/components/ui/Badge";
import { ButtonLink } from "~/components/ui/Button";
import { Dialog } from "~/components/ui/Dialog";
import { MenuPath } from "~/components/ui/MenuPath";
import { Segmented } from "~/components/ui/Field";
import { Tabs } from "~/components/ui/Tabs";
import { EmptyState, ErrorState, Skeleton } from "~/components/ui/Panel";
import { FilterChip } from "~/components/ui/FilterChip";
import { Group, Section } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { SearchInput } from "~/components/ui/Table";
import { copyText } from "~/lib/pyo/clipboard";
import { Tooltip } from "~/components/ui/Tooltip";
import { ObservabilityOff, useObservabilityOn } from "~/components/pyo/ObservabilityOff";
import { fetchAnalytics, type AnalyticsResponse } from "~/lib/pyo/backend";
import { compact, plural } from "~/lib/pyo/format";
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
    view: z.enum(["web", "server"]).optional().catch(undefined),
    cluster: z.string().optional(),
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
 * Two views of a team's services over time. Web analytics: every domain's
 * traffic, from ingress access logs; project and service links land here
 * pre-filtered. Server metrics: CPU and memory of servers and services, from the
 * agents' samples. Laid out like Vercel's: filters, one chart with metric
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
  // A path's or URL's requests in Logs, for the same website and range.
  const logsFor = (q: string, status?: "5xx") =>
    `/observability/logs?${new URLSearchParams({
      ...(site !== "all" ? { site } : {}),
      range,
      ...(status ? { status } : {}),
      q,
    })}`;
  const clusters = clustersIn(s);
  const cluster = clusters.some((c) => c.id === search.cluster)
    ? search.cluster!
    : "all";
  // Server metrics default to a day: they only go back 30 days, sampled each minute.
  const range: TimeRange = search.range ?? (view === "server" ? "24h" : "7d");
  const setFilter = (next: {
    project?: string;
    site?: string;
    range?: TimeRange;
    view?: "web" | "server";
    cluster?: string;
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
  const defaultRange = view === "server" ? "24h" : "7d";
  const filtered =
    (view === "web"
      ? project !== "all" || site !== "all"
      : cluster !== "all") || range !== defaultRange;
  const reset = filtered ? (
    <button
      type="button"
      onClick={() =>
        setFilter({
          project: undefined,
          site: undefined,
          cluster: undefined,
          range: undefined,
        })
      }
      className="ml-1 text-[12px] text-muted-foreground transition-colors hover:text-foreground"
    >
      Clear
    </button>
  ) : null;
  // The page's two sections: underline tabs, above their own filters.
  const viewSwitch = (
    <Tabs
      variant="underline"
      label="Analytics view"
      value={view}
      onChange={(v) =>
        setFilter({
          view: v === "web" ? undefined : v,
          range: undefined,
        })
      }
      items={[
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
      ]}
    />
  );
  const bar = (controls: ReactNode) => (
    <div className="flex flex-wrap items-center gap-1.5">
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
      {viewSwitch}
      {view === "server" ? (
        <>
          {bar(
            clusters.length > 1 ? (
              <FilterChip
                icon={TreeStructureIcon}
                label={clusters.find((c) => c.id === cluster)?.name ?? "All clusters"}
                active={cluster !== "all"}
                menuLabel="Cluster"
                items={[{ value: "all", label: "All clusters" }, ...clusters.map((c) => ({ value: c.id, label: c.name }))]}
                value={cluster}
                onChange={(v) => setFilter({ cluster: v === "all" ? undefined : v })}
              />
            ) : clusters[0] ? (
              // One cluster: nothing to pick, so say what's shown.
              <span className="inline-flex h-7 items-center gap-1.5 px-2 text-[12px] text-muted-foreground">
                <TreeStructureIcon size={13} />
                <span className="font-medium text-foreground">
                  {clusters[0].name}
                </span>
                <Badge>
                  {plural(
                    s.servers.filter((n) => n.clusterId === clusters[0].id).length,
                    "server",
                  )}
                </Badge>
              </span>
            ) : null,
          )}
          <ServerMetrics
            team={s.currentTeamId}
            cluster={cluster}
            range={range}
          />
        </>
      ) : !allSites.length ? (
        <Group>
          <EmptyState
            icon={ChartLineUpIcon}
            title="No websites to analyze yet"
            description="Add a domain to a service."
            action={
              <ButtonLink href="/projects" size="sm">
                Go to projects
              </ButtonLink>
            }
          />
        </Group>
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
  logsFor: (q: string, status?: "5xx") => string;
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
                <button
                  key={m.id}
                  type="button"
                  role="tab"
                  aria-selected={on}
                  onClick={() => setMetric(m.id)}
                  className={`relative border-divider px-4 py-4 text-left transition-colors odd:border-r max-sm:[&:nth-child(-n+2)]:border-b sm:border-r sm:last:border-r-0 sm:px-6 sm:py-5 ${on ? "bg-accent/50" : "hover:bg-accent/25"}`}
                >
                  <span className="block text-[12.5px] font-medium text-muted-foreground">
                    {m.label}
                  </span>
                  <span className="mt-1.5 flex flex-wrap items-center gap-x-2.5 gap-y-1">
                    <span className="text-[22px] font-semibold tabular-nums tracking-tight sm:text-[26px]">
                      {m.value}
                    </span>
                    {Number.isFinite(m.change) ? (
                      <span
                        title="Compared with the previous period"
                        className={`inline-flex items-center gap-0.5 rounded-full px-1.5 py-0.5 text-[11px] font-medium tabular-nums ${
                          Math.abs(m.change) < 0.005
                            ? "bg-muted text-muted-foreground"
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
                    ) : null}
                  </span>
                  {on ? (
                    <span className="absolute inset-x-0 bottom-0 h-0.5 bg-foreground" />
                  ) : null}
                </button>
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
            return {
              ...p,
              text: p.key,
              tip: originFor(p.host) + p.key,
              // Its full URLs, when there's more than the path itself.
              // Without them the path leads to its requests.
              href: variants ? undefined : logsFor(p.key),
              children: variants
                ? urls.map((u) => ({
                    key: u.url,
                    label: <UrlLabel url={u.url} />,
                    text: u.url,
                    tip: originFor(u.host) + u.url,
                    value: u.views,
                    href: logsFor(u.url),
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

type Row = {
  key: string;
  label: ReactNode;
  /** The label as text: for the filter, and shown on hover. */
  text?: string;
  value: number;
  /** Shown under the row when it's opened (a path's full URLs). */
  children?: Row[];
  /** Where the row leads (its requests in Logs). */
  href?: string;
  /** Its full address, shown on hover with a copy button. */
  tip?: string;
};
/** Rows a card shows; the expand button shows them all. */
const SHOWN = 8;

/**
 * One breakdown as its own card: a title and a summary line, the column's
 * name, the top rows over bars as long as their share, and an expand
 * button that opens every row with a filter.
 */
function Card({
  title,
  summary,
  column,
  rows,
  mono,
  note,
  empty = "No data for this range",
}: {
  title: string;
  summary: ReactNode;
  column: string;
  rows: Row[];
  mono?: boolean;
  note?: string;
  empty?: ReactNode;
}) {
  const [all, setAll] = useState(false);
  const sorted = [...rows].sort((x, y) => y.value - x.value);
  return (
    <section aria-label={title} className="flex h-full min-w-0 flex-col rounded-xl border border-frame-border bg-muted">
      <div className="flex items-start justify-between gap-3 px-4 pb-2 pt-3.5">
        <div className="min-w-0">
          <h2 className="text-[13px] font-semibold text-foreground">{title}</h2>
          <p className="mt-0.5 truncate text-[12px] text-muted-foreground">{summary}</p>
        </div>
        {rows.length > SHOWN ? (
          <button
            type="button"
            onClick={() => setAll(true)}
            aria-label={`Show all: ${title}`}
            title="Show all"
            className="-mr-1.5 inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <CornersOutIcon size={14} />
          </button>
        ) : null}
      </div>
      {rows.length ? (
        <>
          <div className="flex justify-end px-4 pb-1 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">
            {column}
          </div>
          <Rows rows={sorted.slice(0, SHOWN)} mono={mono} />
        </>
      ) : (
        <p className="flex min-h-40 flex-1 items-center justify-center px-4 pb-6 text-center text-[12.5px] text-muted-foreground">
          {empty}
        </p>
      )}
      <Dialog open={all} onClose={() => setAll(false)} title={title} description={summary} width="max-w-2xl">
        {all ? <AllRows rows={sorted} mono={mono} column={column} note={note} /> : null}
      </Dialog>
    </section>
  );
}

/** Rows over bars, each opening to its children (a path's URLs). */
function Rows({ rows, mono }: { rows: Row[]; mono?: boolean }) {
  const [open, setOpen] = useState<string | null>(null);
  const top = Math.max(1, ...rows.map((r) => r.value));
  return (
    <ul className="flex-1 space-y-0.5 px-2 pb-2">
      {rows.map((r) => {
        const opened = open === r.key && !!r.children?.length;
        return (
          <li key={r.key}>
            <BarRow
              r={r}
              top={top}
              mono={mono}
              open={r.children?.length ? opened : undefined}
              onToggle={() => setOpen(opened ? null : r.key)}
            />
            {opened ? (
              <ul className="mb-1 ml-4 space-y-0.5 border-l border-divider pl-2">
                {r.children!.map((c) => (
                  <li key={c.key}>
                    <BarRow r={c} top={top} mono small />
                  </li>
                ))}
              </ul>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}

/** Every row of a card, with a filter. */
function AllRows({ rows, mono, column, note }: { rows: Row[]; mono?: boolean; column: string; note?: string }) {
  const [query, setQuery] = useState("");
  const shown = rows.filter(
    (r) => !query || (r.text ?? String(r.label)).toLowerCase().includes(query.toLowerCase()),
  );
  return (
    <div className="space-y-2">
      <SearchInput value={query} onChange={setQuery} placeholder="Filter…" label="Filter" className="w-full" />
      <div className="max-h-[60vh] overflow-y-auto rounded-xl bg-background/40">
        <div className="flex justify-end px-4 pb-1 pt-2 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">
          {column}
        </div>
        {shown.length ? (
          <Rows rows={shown} mono={mono} />
        ) : (
          <p className="px-4 py-8 text-center text-[12.5px] text-muted-foreground">Nothing matches</p>
        )}
      </div>
      {note ? <p className="px-1 text-[12px] text-muted-foreground">{note}</p> : null}
    </div>
  );
}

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

/** A row of a top list: its label over a bar as long as its share, the
 * number on the right. A row with an address shows it on hover, with a
 * copy button at the end. */
function BarRow({
  r,
  top,
  mono,
  small,
  open,
  onToggle,
}: {
  r: Row;
  top: number;
  mono?: boolean;
  small?: boolean;
  /** Whether its children show; undefined when it has none. */
  open?: boolean;
  onToggle?: () => void;
}) {
  const text = (
    <span
      className={`block min-w-0 truncate ${mono ? (small ? "font-mono text-[11.5px]" : "font-mono text-[12px]") : ""}`}
      title={r.tip ? undefined : (r.text ?? (typeof r.label === "string" ? r.label : undefined))}
    >
      {r.label}
    </span>
  );
  const body = (
    <>
      <span
        aria-hidden
        className="absolute inset-y-0 left-0 rounded-md bg-primary/10 transition-colors group-hover:bg-primary/18"
        style={{ width: `${(r.value / top) * 100}%` }}
      />
      <span className="relative flex min-w-0 items-center gap-1.5">
        {open !== undefined ? (
          <CaretRightIcon
            size={11}
            className={`shrink-0 text-muted-foreground transition-transform ${open ? "rotate-90" : ""}`}
          />
        ) : null}
        {r.tip ? (
          <>
            <Tooltip
              focusable={false}
              className="min-w-0"
              content={<span className="block max-w-[28rem] break-all font-mono text-[10.5px] leading-snug">{r.tip}</span>}
            >
              {text}
            </Tooltip>
            <CopyInline value={r.tip} />
          </>
        ) : (
          text
        )}
      </span>
      <span className={`relative shrink-0 tabular-nums ${small ? "text-[12px] text-muted-foreground" : ""}`}>
        {compact(r.value)}
      </span>
    </>
  );
  const cls = `group relative flex min-w-0 flex-1 items-center justify-between gap-3 rounded-md px-2.5 text-left ${small ? "h-7 text-[12px]" : "h-8 text-[13px]"}`;
  const row =
    open !== undefined ? (
      <button type="button" aria-expanded={open} onClick={onToggle} className={cls}>
        {body}
      </button>
    ) : r.href ? (
      <AppLink href={r.href} className={`${cls} transition-colors hover:bg-accent/40`}>
        {body}
      </AppLink>
    ) : (
      <div className={cls}>{body}</div>
    );
  return row;
}

/** A copy button right after a row's label. The row itself is a link or a
 * button, so this is a span that keeps its click to itself. */
function CopyInline({ value }: { value: string }) {
  const [done, setDone] = useState(false);
  const copy = async (e: React.SyntheticEvent) => {
    e.preventDefault();
    e.stopPropagation();
    try {
      await copyText(value);
      setDone(true);
      setTimeout(() => setDone(false), 1200);
    } catch {
      // Nothing could copy it.
    }
  };
  return (
    <span
      role="button"
      tabIndex={0}
      aria-label="Copy the address"
      title="Copy the address"
      onClick={copy}
      onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && copy(e)}
      className="inline-flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground opacity-0 transition hover:bg-accent hover:text-foreground focus:opacity-100 group-hover:opacity-100"
    >
      {done ? <CheckIcon size={12} className="text-success" /> : <CopyIcon size={12} />}
    </span>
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
