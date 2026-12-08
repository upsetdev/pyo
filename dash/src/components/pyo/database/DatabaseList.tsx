import { DatabaseIcon, PlusIcon } from "@phosphor-icons/react";
import { useMemo, useState, type ReactNode } from "react";
import { TimeAgo } from "~/components/pyo/common";
import {
  ENGINE_ICON,
  ENGINE_LABEL,
  SIZES,
  dbState,
  engineDetail,
  engineParts,
  sizeParts,
} from "~/components/pyo/Databases";
import { CARD_HOVER, useStoredView, ViewToggle } from "~/components/pyo/ProjectCard";
import { AppLink } from "~/components/ui/AppLink";
import { Badge, Dot, LabelRow, TitleCount, Facts } from "~/components/ui/Badge";
import { ButtonLink } from "~/components/ui/Button";
import { FilterBar } from "~/components/ui/FilterBar";
import { SortChip } from "~/components/ui/FilterChip";
import { Group, GroupedPage } from "~/components/ui/Grouped";
import { EmptyState, NoMatches } from "~/components/ui/Panel";
import { plural } from "~/lib/pyo/format";
import { DB_SECTION, databaseHref, usePyo } from "~/lib/pyo/store";
import type { Database } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

// One engine's databases: the sidebar's Postgres, MySQL and KV (/postgres,
// /mysql, /kv). Laid out as the projects page is: one bar (search, sort,
// view), then cards or rows.

type SortKey = "created" | "name" | "storage";
const SORTS: Record<SortKey, string> = {
  created: "Newest",
  name: "Name",
  storage: "Most storage",
};

export const databaseListRoute = (engine: Database["engine"]) => ({
  head: () => ({ meta: seo({ title: ENGINE_LABEL[engine] }) }),
  component: () => <DatabaseList engine={engine} />,
});

function DatabaseList({ engine }: { engine: Database["engine"] }) {
  const s = usePyo();
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<SortKey>("created");
  // One choice for all three engines' pages.
  const [view, setView] = useStoredView("pyo:databases-view");
  const title = ENGINE_LABEL[engine];
  const newHref = `/${DB_SECTION[engine]}/new`;
  const all = (s.databases ?? []).filter(
    (d) => d.teamId === s.currentTeamId && d.engine === engine,
  );
  const cluster = (id: string) =>
    s.clusters.find((c) => c.id === id)?.name ?? "—";
  const rows = useMemo(() => {
    const q = query.trim().toLowerCase();
    return all
      .filter(
        (d) =>
          !q ||
          d.name.includes(q) ||
          engineDetail(d).toLowerCase().includes(q) ||
          cluster(d.clusterId).toLowerCase().includes(q),
      )
      .sort((a, b) =>
        sort === "name"
          ? a.name.localeCompare(b.name)
          : sort === "storage"
            ? b.storageGi - a.storageGi || a.name.localeCompare(b.name)
            : b.createdAt - a.createdAt,
      );
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [all, query, sort, s.clusters]);

  return (
    <GroupedPage
      wide
      title={all.length ? <TitleCount n={all.length}>{title}</TitleCount> : title}
      actions={
        <ButtonLink href={newHref} size="sm" variant="secondary">
          <PlusIcon size={13} weight="bold" /> New database
        </ButtonLink>
      }
    >
      {all.length ? (
        <div className="space-y-2">
          <FilterBar
            search={{ value: query, onChange: setQuery, label: "Search databases", shortcut: "/" }}
            filtering={!!query.trim()}
            onClear={() => setQuery("")}
            sort={<SortChip value={sort} onChange={setSort} options={SORTS} />}
            right={<ViewToggle value={view} onChange={setView} />}
          />
          {!rows.length ? (
            <NoMatches
              query={query}
              what="databases"
              hint="Try another name or cluster."
              onClear={() => setQuery("")}
            />
          ) : view === "grid" ? (
            <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
              {rows.map((d) => (
                <DatabaseCard key={d.id} d={d} cluster={cluster(d.clusterId)} />
              ))}
            </div>
          ) : (
            <ul className="list-rows overflow-hidden rounded-xl border border-frame-border bg-muted">
              {rows.map((d) => (
                <DatabaseRow key={d.id} d={d} cluster={cluster(d.clusterId)} />
              ))}
            </ul>
          )}
        </div>
      ) : (
        <Group>
          <EmptyState
            icon={DatabaseIcon}
            title={`No ${title} databases yet`}
            description={
              engine === "valkey"
                ? "Redis-compatible, on your own servers."
                : "With failover and backups, on your own servers."
            }
            action={
              <ButtonLink href={newHref} size="sm">
                New database
              </ButtonLink>
            }
          />
        </Group>
      )}
    </GroupedPage>
  );
}

/** A database as one row of the list view: the projects list's columns, with a database's facts. */
function DatabaseRow({ d, cluster }: { d: Database; cluster: string }) {
  const st = dbState(d);
  const ready = d.status?.readyInstances ?? 0;
  return (
    <li className="relative grid grid-cols-[minmax(0,1fr)_auto] items-center gap-x-6 px-5 py-3.5 transition-colors hover:bg-accent/40 md:grid-cols-[minmax(0,1fr)_minmax(0,220px)_160px_140px]">
      <div className="min-w-0">
        <p className="flex min-w-0 items-center gap-2">
          <AppLink
            href={databaseHref(d.engine, d.id)}
            className="truncate text-[14px] font-semibold after:absolute after:inset-0 focus:outline-none focus-visible:underline"
          >
            {d.name}
          </AppLink>
          <span title={st.label} className="inline-flex shrink-0">
            <Dot tone={st.tone} className="h-2 w-2" />
            <span className="sr-only">{st.label}</span>
          </span>
        </p>
        <p className="truncate text-[13px] text-muted-foreground">
          <Facts parts={engineParts(d)} />
        </p>
      </div>
      <div className="hidden min-w-0 md:block">
        <LabelRow className="text-[12.5px] text-muted-foreground">
          <span className="truncate">{SIZES.find((x) => x.value === d.size)?.label ?? d.size}</span>
          <Badge>{d.storageGi} GiB</Badge>
          <Badge tone={d.instances > 1 ? "info" : "neutral"}>{d.instances > 1 ? "HA" : "Single"}</Badge>
        </LabelRow>
      </div>
      <p className="hidden truncate text-[12.5px] text-muted-foreground md:block">
        <LabelRow>
          <span className="truncate">{cluster}</span>
          <Badge>
            {ready}/{d.instances} ready
          </Badge>
        </LabelRow>
      </p>
      <p className="truncate text-right text-[12.5px] text-muted-foreground">
        Created <TimeAgo at={d.createdAt} />
      </p>
    </li>
  );
}

function DatabaseCard({ d, cluster }: { d: Database; cluster: string }) {
  const st = dbState(d);
  const EngineIcon = ENGINE_ICON[d.engine];
  const ready = d.status?.readyInstances ?? 0;
  return (
    <article
      className={`group/card relative flex flex-col gap-4 rounded-xl border border-frame-border bg-muted p-5 ${CARD_HOVER} has-[a:focus-visible]:ring-2 has-[a:focus-visible]:ring-primary/40`}
    >
      <div className="flex items-start gap-3">
        <span
          aria-hidden
          className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-accent text-muted-foreground"
        >
          <EngineIcon size={17} />
        </span>
        <div className="min-w-0 flex-1">
          <h3 className="flex min-w-0 items-center gap-2 text-[14px] font-semibold">
            <AppLink
              href={databaseHref(d.engine, d.id)}
              className="truncate after:absolute after:inset-0 after:rounded-[14px] focus:outline-none"
            >
              {d.name}
            </AppLink>
            <span title={st.label} className="inline-flex">
              <Dot tone={st.tone} className="h-2 w-2" />
              <span className="sr-only">{st.label}</span>
            </span>
          </h3>
          <p className="truncate text-[12.5px] text-muted-foreground">
            <Facts parts={engineParts(d)} />
          </p>
        </div>
        <Badge tone={d.instances > 1 ? "info" : "neutral"}>
          {d.instances > 1 ? "HA" : "Single"}
        </Badge>
      </div>
      <dl className="grid grid-cols-3 gap-x-4 gap-y-2 text-[12.5px]">
        <Item label="Size" className="col-span-3">
          <LabelRow>
            {SIZES.find((x) => x.value === d.size)?.label ?? d.size}
            {sizeParts(d).map((p) => (
              <Badge key={p}>{p}</Badge>
            ))}
          </LabelRow>
        </Item>
        <Item label="Storage">{d.storageGi} GiB</Item>
        <Item label="Cluster">{cluster}</Item>
        <Item label="Ready">
          {ready}/{d.instances}
        </Item>
      </dl>
      <p className="mt-auto flex items-center justify-between gap-2 border-t border-divider pt-3 text-[12px] text-muted-foreground">
        <span>
          {d.connections.length
            ? `${plural(d.connections.length, "service")} connected`
            : "No services connected"}
        </span>
        <span>
          Created <TimeAgo at={d.createdAt} />
        </span>
      </p>
    </article>
  );
}

function Item({
  label,
  className = "",
  children,
}: {
  label: string;
  className?: string;
  children: ReactNode;
}) {
  return (
    <div className={`min-w-0 ${className}`}>
      <dt className="text-[11.5px] text-muted-foreground">{label}</dt>
      <dd className="truncate text-foreground">{children}</dd>
    </div>
  );
}
