import { Sparkline } from "~/components/charts/Charts";
import { CircleHalfIcon, GlobeIcon, PlusIcon } from "@phosphor-icons/react";
import { Link, createFileRoute, useNavigate } from "@tanstack/react-router";
import { useMemo, useState } from "react";
import { DomainKind, DomainLock, DomainMark, DomainNote } from "~/components/pyo/DomainState";
import { TimeAgo } from "~/components/pyo/common";
import { CARD_HOVER, useStoredView, ViewToggle } from "~/components/pyo/ProjectCard";
import { AppLink } from "~/components/ui/AppLink";
import { Badge, LabelRow, TitleCount } from "~/components/ui/Badge";
import { FilterBar } from "~/components/ui/FilterBar";
import { FilterChip, SortChip } from "~/components/ui/FilterChip";
import { GroupedPage } from "~/components/ui/Grouped";
import { Button } from "~/components/ui/Button";
import { AddDomainDialog } from "~/components/pyo/AddDomainDialog";
import { EmptyState, NoMatches, Panel } from "~/components/ui/Panel";
import { Table, Td, Th, Tr } from "~/components/ui/Table";
import { onlyRedirects, redirectTarget } from "~/components/pyo/DomainRules";
import { fetchDomainTraffic } from "~/lib/pyo/backend";
import { compact } from "~/lib/pyo/format";
import { hostsOf } from "~/lib/pyo/hosts";
import { currentSlug } from "~/lib/pyo/paths";
import { useQuery } from "~/lib/pyo/query";
import { servicePath, usePyo, type PyoState } from "~/lib/pyo/store";
import type { Application, Domain, Project } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

// Every hostname the team serves, with where it goes and its requests over
// the last day. Laid out as the projects page is: one bar (search, filter,
// sort, view), then rows or cards. Opening one shows its routes, redirects and
// headers. Add one here (picking its service) or on the service.
const SORTS = {
  domain: "Domain",
  newest: "Newest first",
  service: "Service",
  attention: "Needs attention",
} as const;

export const Route = createFileRoute("/_app/$team/domains")({
  head: () => ({ meta: seo({ title: "Domains" }) }),
  component: Domains,
});

function Domains() {
  const s = usePyo();
  const navigate = useNavigate();
  const [q, setQ] = useState("");
  const [adding, setAdding] = useState(false);
  const [filter, setFilter] = useState<"all" | "waiting">("all");
  const [sort, setSort] = useState<"domain" | "newest" | "service" | "attention">(
    "domain",
  );
  // The table first: a hostname reads best in a row.
  const [view, setView] = useStoredView("pyo:domains-view", "list");
  const rows = useMemo(
    () =>
      hostsOf(s).map((h) => ({
        h,
        d: h.primary.d,
        a: h.primary.a,
        project: s.projects.find((p) => p.id === h.primary.a.projectId),
        services: [
          ...new Set(
            h.entries.filter((e) => !onlyRedirects(e.d)).map((e) => e.a.id),
          ),
        ],
      })),
    [s],
  );
  const traffic = useDomainTraffic(s, rows.length > 0);
  const waiting = rows.filter((r) => r.d.status !== "active").length;
  const needle = q.trim().toLowerCase();
  const byHost = (x: (typeof rows)[number], y: (typeof rows)[number]) =>
    x.d.hostname.localeCompare(y.d.hostname);
  const shown = rows
    .filter(
      (r) =>
        (filter === "all" || r.d.status !== "active") &&
        (!needle ||
          [r.d.hostname, ...r.h.entries.map((e) => e.a.name), r.project?.name ?? ""].some((x) =>
            x.toLowerCase().includes(needle),
          )),
    )
    .sort((x, y) =>
      sort === "newest"
        ? y.d.createdAt - x.d.createdAt
        : sort === "service"
          ? x.a.name.localeCompare(y.a.name) || byHost(x, y)
          : sort === "attention"
            ? Number(x.d.status === "active") -
                Number(y.d.status === "active") || byHost(x, y)
            : byHost(x, y),
    );

  return (
    <GroupedPage
      wide
      title={rows.length ? <TitleCount n={rows.length}>Domains</TitleCount> : "Domains"}
      actions={
        <Button size="sm" variant="secondary" onClick={() => setAdding(true)}>
          <PlusIcon size={13} weight="bold" /> Add domain
        </Button>
      }
    >
      {rows.length ? (
        <div className="space-y-2">
          <FilterBar
            search={{ value: q, onChange: setQ, label: "Search by domain, service or project", shortcut: "/" }}
            filtering={!!needle || filter !== "all"}
            onClear={() => {
              setQ("");
              setFilter("all");
            }}
            sort={<SortChip value={sort} onChange={setSort} options={SORTS} />}
            right={<ViewToggle value={view} onChange={setView} />}
          >
            {waiting || filter !== "all" ? (
              <FilterChip
                icon={CircleHalfIcon}
                name="Status"
                label="Waiting for DNS"
                items={[
                  { value: "all", label: `All (${rows.length})` },
                  { value: "waiting", label: `Waiting for DNS (${waiting})` },
                ]}
                value={filter}
                onChange={(v) => setFilter(v as typeof filter)}
              />
            ) : null}
          </FilterBar>
          {!shown.length ? (
            <NoMatches
              query={q}
              what="domains"
              hint="Try another domain, service or project."
              onClear={() => {
                setQ("");
                setFilter("all");
              }}
            />
          ) : view === "grid" ? (
            <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
              {shown.map((r) => (
                <DomainCard key={r.h.hostname} r={r} hostname={r.h.hostname} traffic={traffic} />
              ))}
            </div>
          ) : (
            <Panel>
              <Table fluid>
                <thead>
                  <tr>
                    <Th>Domain</Th>
                    <Th className="hidden sm:table-cell">Routed to</Th>
                    <Th className="hidden md:table-cell">Requests, 24h</Th>
                    <Th className="hidden lg:table-cell">Added</Th>
                  </tr>
                </thead>
                <tbody>
                  {shown.map((r) => (
                    <Tr
                      key={r.h.hostname}
                      onClick={() =>
                        void navigate({
                          to: "/$team/domains/$hostname",
                          params: { team: currentSlug(), hostname: r.h.hostname },
                        })
                      }
                    >
                      <Td className="py-4 max-sm:w-full max-sm:max-w-0">
                        <span className="flex min-w-0 items-center gap-2">
                          <DomainLock
                            d={r.d}
                            certs={s.certificates}
                            notDeployed={!r.a.currentDeploymentId}
                          />
                          <Link
                            to="/$team/domains/$hostname"
                            params={{
                              team: currentSlug(),
                              hostname: r.h.hostname,
                            }}
                            onClick={(e) => e.stopPropagation()}
                            className="min-w-0 truncate text-[14px] text-foreground transition-colors hover:text-primary"
                          >
                            {r.d.hostname}
                          </Link>
                          <DomainNote
                            d={r.d}
                            certs={s.certificates}
                            notDeployed={!r.a.currentDeploymentId}
                          />
                          <DomainMark d={r.d} clusterId={r.a.clusterId} />
                          <DomainKind hostname={r.d.hostname} />
                        </span>
                        <span className="mt-1 block truncate text-[12px] text-muted-foreground sm:hidden">
                          <RoutedTo {...r} />
                        </span>
                      </Td>
                      <Td className="hidden py-4 text-[13px] sm:table-cell">
                        <RoutedTo {...r} />
                      </Td>
                      <Td className="hidden w-[200px] py-4 md:table-cell">
                        <Traffic
                          hostname={r.h.hostname}
                          loading={traffic.loading}
                          byHost={traffic.byHost}
                        />
                      </Td>
                      <Td className="hidden whitespace-nowrap py-4 text-[13px] text-muted-foreground lg:table-cell">
                        <TimeAgo at={r.d.createdAt} />
                      </Td>
                    </Tr>
                  ))}
                </tbody>
              </Table>
            </Panel>
          )}
        </div>
      ) : (
        <Panel>
          <EmptyState
            icon={GlobeIcon}
            title="No domains yet"
            description="Point a hostname at one of your services."
            action={
              <Button size="sm" onClick={() => setAdding(true)}>
                Add domain
              </Button>
            }
          />
        </Panel>
      )}
      <AddDomainDialog open={adding} onClose={() => setAdding(false)} />
    </GroupedPage>
  );
}

type Row = {
  d: Domain;
  a: Application;
  project?: Project;
  services: string[];
};

/** A hostname as a card, laid out as a project's: its name and traffic, then where it goes and when it was added. */
function DomainCard({
  r,
  hostname,
  traffic,
}: {
  r: Row;
  hostname: string;
  traffic: ReturnType<typeof useDomainTraffic>;
}) {
  const s = usePyo();
  const notDeployed = !r.a.currentDeploymentId;
  return (
    <article
      className={`group/card relative flex min-w-0 flex-col rounded-xl border border-frame-border bg-muted p-5 ${CARD_HOVER} has-[a:focus-visible]:ring-2 has-[a:focus-visible]:ring-primary/40`}
    >
      <h3 className="flex min-w-0 items-center gap-2 text-[14px] font-semibold">
        <DomainLock d={r.d} certs={s.certificates} notDeployed={notDeployed} />
        {/* The link covers the card; the service's link sits above it. */}
        <Link
          to="/$team/domains/$hostname"
          params={{ team: currentSlug(), hostname }}
          className="min-w-0 truncate after:absolute after:inset-0 after:rounded-xl focus:outline-none"
        >
          {r.d.hostname}
        </Link>
      </h3>
      <p className="mt-1.5 flex min-h-5 flex-wrap items-center gap-1.5">
        <DomainNote d={r.d} certs={s.certificates} notDeployed={notDeployed} />
        <DomainMark d={r.d} clusterId={r.a.clusterId} />
        <DomainKind hostname={r.d.hostname} />
      </p>
      <div className="mt-6">
        <Traffic hostname={hostname} loading={traffic.loading} byHost={traffic.byHost} />
      </div>
      <p className="mt-auto flex min-w-0 items-center justify-between gap-3 pt-6 text-[12.5px] text-muted-foreground">
        <span className="relative z-10 min-w-0 truncate">
          <RoutedTo {...r} />
        </span>
        <span className="shrink-0">
          <TimeAgo at={r.d.createdAt} />
        </span>
      </p>
    </article>
  );
}

/** Where a hostname goes: its service and project, several services, or a redirect. */
function RoutedTo({ d, a, project, services }: Row) {
  if (services.length > 1) return <>{services.length} services</>;
  if (onlyRedirects(d))
    return (
      <span className="font-mono text-[12.5px] text-muted-foreground">
        →{" "}
        {redirectTarget(
          d.redirects!.find((x) => x.path === "/") ?? d.redirects![0],
        )}
      </span>
    );
  return (
    <LabelRow>
      <AppLink
        href={servicePath(a.id)}
        onClick={(e) => e.stopPropagation()}
        className="text-foreground hover:text-primary"
      >
        {a.name}
      </AppLink>
      {project ? <Badge>{project.name}</Badge> : null}
    </LabelRow>
  );
}

const SPARK_W = 112;

/**
 * Requests per hostname over the last day, one request for the whole list.
 * None while analytics is off, and a failed load shows as no data.
 */
function useDomainTraffic(s: PyoState, any: boolean) {
  const team = s.currentTeamId;
  const on = s.observabilitySettings.enabled && any;
  const q = useQuery(
    `domain-traffic:${team}:${on}`,
    () => (on ? fetchDomainTraffic(team, "24h") : Promise.resolve(null)),
    { refreshMs: 60_000 },
  );
  const byHost = useMemo(
    () =>
      new Map(
        (q.status === "success" ? (q.data?.domains ?? []) : []).map((x) => [
          x.host,
          x,
        ]),
      ),
    [q],
  );
  return { loading: on && q.status === "loading", byHost };
}

/**
 * A sparkline and the total, in a box of fixed size: a faint line while
 * loading, a dash without requests. `hostname` in lower case, as the API
 * sends it.
 */
function Traffic({
  hostname,
  loading,
  byHost,
}: {
  hostname: string;
  loading: boolean;
  byHost: Map<string, { requests: number; series: number[] }>;
}) {
  const t = byHost.get(hostname);
  return (
    <span className="flex h-7 items-center gap-3">
      {loading ? (
        <span
          aria-hidden
          className="block h-px bg-divider"
          style={{ width: SPARK_W }}
        />
      ) : t ? (
        <>
          <Sparkline
            values={t.series}
            width={SPARK_W}
            height={28}
            area
            label={`${hostname}, requests over the last 24 hours`}
          />
          <span className="text-[13px] tabular-nums">
            {compact(t.requests, true)}
          </span>
        </>
      ) : (
        <span className="text-muted-foreground">—</span>
      )}
    </span>
  );
}
