import { ArrowClockwiseIcon, DatabaseIcon, DotsThreeIcon, DownloadSimpleIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Outlet, redirect, useParams, useRouterState } from "@tanstack/react-router";
import { IconTile } from "~/components/pyo/common";
import { ENGINE_ICON, SetupTime, dbState, engineDetail } from "~/components/pyo/Databases";
import { Status } from "~/components/ui/Badge";
import { Button, ButtonLink } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Menu } from "~/components/ui/Menu";
import { importing } from "~/lib/pyo/imports";
import { EmptyState, Page, PageHeader } from "~/components/ui/Panel";
import { RouteTabs } from "~/components/ui/Table";
import { databaseTabs, routeTabs, tabPaths } from "~/lib/pyo/tabs";
import { DB_SECTION, api, databaseHref, getState, usePyo, type DbSection } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Database } from "~/lib/pyo/types";

// A database's pages live under its engine's section: /postgres/<id>/...,
// /mysql/<id>/... and /kv/<id>/.... Each section has thin route files that
// render these pages.

/** The database a page under /<engine>/<id> is about. */
export function useDatabase(): Database | undefined {
  const { databaseId } = useParams({ strict: false });
  const s = usePyo();
  return s.databases.find((d) => d.id === databaseId && d.teamId === s.currentTeamId);
}

/**
 * Where a database page belongs: its engine's section, the same tab (dropped
 * when the engine has no such tab) and query. Undefined: unknown database.
 */
export function canonicalDatabaseHref(team: string, id: string, rest: string[], searchStr = "", hash = "") {
  const d = getState().databases.find((x) => x.id === id);
  if (!d) return undefined;
  const [tab = "", ...deeper] = rest.filter(Boolean);
  const known = tabPaths(databaseTabs(d)).includes(tab);
  const path = databaseHref(d.engine, d.id, known ? [tab, ...deeper].join("/") : "");
  return `/${team}${path}${known ? searchStr : ""}${hash ? `#${hash}` : ""}`;
}

/** What a restart does to connections (pyo-api's databases.rs `restart_effect`). */
function restartEffect(d: Database) {
  if (d.instances <= 1) {
    return d.engine === "postgres" && d.pooler
      ? "Queries through the pooler wait a few seconds while it restarts. Direct connections drop and reconnect."
      : "It's unavailable for a few seconds. Connections drop and reconnect.";
  }
  return d.engine === "valkey"
    ? "Replicas restart first, then the primary hands over. Writes pause for about a second."
    : "Replicas restart first, then the primary hands over to one. Queries running during the handover can fail, so retry them.";
}

/** The route options of /<section>/<id>: a database of another engine moves to its own section. */
export const databaseRoute = (section: DbSection) => ({
  beforeLoad: ({
    params,
    location,
  }: {
    params: { team: string; databaseId: string };
    location: { pathname: string; searchStr: string; hash: string };
  }) => {
    const d = getState().databases.find((x) => x.id === params.databaseId);
    if (!d || DB_SECTION[d.engine] === section) return;
    const rest = location.pathname.split("/").filter(Boolean).slice(3);
    const href = canonicalDatabaseHref(params.team, d.id, rest, location.searchStr, location.hash);
    if (href) throw redirect({ href, replace: true });
  },
  component: () => <DatabaseLayout section={section} />,
});

function DatabaseLayout({ section }: { section: DbSection }) {
  const d = useDatabase();
  const s = usePyo();
  const pathname = useRouterState({ select: (r) => r.location.pathname });
  const role = s.members.find((m) => m.teamId === s.currentTeamId && m.email === s.user.email)?.role;
  const admin = role === "owner" || role === "admin";
  const [restartOpen, setRestartOpen] = useState(false);
  if (!d)
    return (
      <Page>
        <EmptyState
          icon={DatabaseIcon}
          title="Database not found"
          description="It may have been deleted."
          action={
            <ButtonLink href={`/${section}`} size="sm" variant="secondary">
              All databases
            </ButtonLink>
          }
        />
      </Page>
    );
  const st = dbState(d);
  const base = databaseHref(d.engine, d.id);
  return (
    <Page>
      <div className="space-y-4">
        <PageHeader
          icon={<IconTile icon={ENGINE_ICON[d.engine]} size="lg" />}
          title={
            <span className="flex items-center gap-2.5">
              {d.name}
              <Status tone={st.tone} label={<>{st.label}<SetupTime d={d} /></>} className="text-[13px] font-normal" />
            </span>
          }
          description={`${engineDetail(d)} on ${s.clusters.find((c) => c.id === d.clusterId)?.name ?? "a cluster"}`}
          actions={
            <span className="flex items-center gap-2">
              {/* Not on the Connect tab itself. */}
              {pathname.endsWith("/connect") ? null : (
                <ButtonLink href={`${base}/connect`} size="sm" variant="secondary">
                  Connect
                </ButtonLink>
              )}
              {admin ? (
                <Menu
                  label="More"
                  items={[
                    ...(d.engine !== "valkey"
                      ? [
                          {
                            label: "Import…",
                            icon: <DownloadSimpleIcon size={14} />,
                            disabled: importing(d) || d.state !== "active" || !!d.restoredFrom,
                            hint: "Into an empty database",
                            href: `/import?engine=${d.engine}&into=${d.id}`,
                          },
                        ]
                      : []),
                    {
                      label: "Restart…",
                      icon: <ArrowClockwiseIcon size={14} />,
                      disabled: d.state !== "active" || importing(d) || (d.status?.phase !== "Ready" && d.status?.phase !== "Degraded"),
                      hint: "While it runs",
                      onSelect: () => setRestartOpen(true),
                    },
                  ]}
                  trigger={(t) => (
                    <Button {...t} variant="secondary" size="icon" className="h-8 w-8" aria-label="More">
                      <DotsThreeIcon size={16} weight="bold" />
                    </Button>
                  )}
                />
              ) : null}
            </span>
          }
        />
        <RouteTabs
          label="Database sections"
          tabs={routeTabs(databaseTabs(d), base)}
        />
      </div>
      <Outlet />
      <ConfirmDialog
        open={restartOpen}
        onClose={() => setRestartOpen(false)}
        onConfirm={async () => {
          setRestartOpen(false);
          const r = await api.restartDatabase(d.id);
          if ("error" in r) toast({ tone: "error", title: "Not restarted", description: r.error });
          else toast({ title: `Restarting ${d.name}` });
        }}
        tone="primary"
        title={`Restart ${d.name}?`}
        description={restartEffect(d)}
        confirmLabel="Restart"
      />
    </Page>
  );
}

/**
 * A tab this engine doesn't have (MySQL has no Extensions): the database's
 * overview. Runs after databaseRoute, which moves a database of another
 * engine (a KV database's Extensions) to its own section first.
 */
export const missingTabRoute = {
  beforeLoad: ({ params }: { params: { team: string; databaseId: string } }) => {
    const d = getState().databases.find((x) => x.id === params.databaseId);
    if (d) throw redirect({ href: `/${params.team}${databaseHref(d.engine, d.id)}`, replace: true });
  },
  component: () => null,
};
