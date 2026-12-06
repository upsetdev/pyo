import {
  ArrowSquareOutIcon,
  CircleHalfIcon,
  CubeIcon,
  DotsThreeIcon,
  HardDrivesIcon,
  MonitorIcon,
  PackageIcon,
  PauseIcon,
  PlayIcon,
  TerminalWindowIcon,
  TrashIcon,
} from "@phosphor-icons/react";
import { StatGrid, StatTile } from "~/components/ui/Stat";
import { Facts } from "~/components/ui/Badge";
import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { CloudProgress } from "~/components/pyo/Hetzner";
import { TailnetLockWait } from "~/components/pyo/TailnetLock";
import { siGooglechrome } from "simple-icons";
import { BrandMark } from "~/components/pyo/common";
import { TemplateMark, templateOf, TemplateTip } from "~/components/pyo/sandbox/TemplateMark";
import {
  act,
  SandboxStatus,
  ServerState,
  useNow,
  useDesktopNotes,
  useSandboxes,
} from "~/components/pyo/sandbox/common";
import { Button, ButtonLink } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { FilterBar } from "~/components/ui/FilterBar";
import { FilterChip } from "~/components/ui/FilterChip";
import { Menu } from "~/components/ui/Menu";
import { NewButton } from "~/components/ui/NewButton";
import {
  EmptyState,
  ErrorState,
  
  
  Page,
  PageHeader,
  Panel,
} from "~/components/ui/Panel";
import { Table, Td, Th, Tr } from "~/components/ui/Table";
import { Tooltip } from "~/components/ui/Tooltip";
import { plural, timeAgo } from "~/lib/pyo/format";
import { currentSlug } from "~/lib/pyo/paths";
import { useQuery } from "~/lib/pyo/query";
import {
  ended,
  NEEDS_UPDATE,
  sandboxApi,
  sizeParts,
  timeLeft,
  type Sandbox,
  type SandboxTemplate,
  isDesktop,
  openDesktop,
} from "~/lib/pyo/sandbox";
import { roleIn, sandboxServersIn, usePyo } from "~/lib/pyo/store";
import type { SandboxServer } from "~/lib/pyo/sandbox";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/sandboxes/")({
  head: () => ({ meta: seo({ title: "Sandboxes" }) }),
  component: SandboxesPage,
});

// The team's sandboxes. With no sandbox server and no sandboxes it's an
// empty state like the databases', whose button opens Add sandbox server
// (sandboxes/servers/new). Servers still being set up show above the list.
// Sandboxes aren't in the snapshot, so the list polls on its own.

type Filter = "live" | "running" | "paused" | "ended";

function SandboxesPage() {
  const s = usePyo();
  const servers = sandboxServersIn(s);
  const q = useSandboxes(s.currentTeamId);
  const tq = useQuery(`sandbox-templates:${s.currentTeamId}`, () => sandboxApi.templates(s.currentTeamId));
  const [filter, setFilter] = useState<Filter>("live");
  const [template, setTemplate] = useState("");
  const [query, setQuery] = useState("");
  const [deleting, setDeleting] = useState<Sandbox | null>(null);
  const role = roleIn(s);
  const canUse = role !== "viewer";
  const canManage = role === "owner" || role === "admin";
  const now = useNow();
  const pending = servers.filter(
    (x) => x.state === "joining" || x.state === "refused" || (x.cloud && x.cloud.state !== "ready"),
  );

  const all = q.status === "success" ? q.data.sandboxes : [];
  const live = all.filter((x) => !ended(x));
  const templates = [...new Set(all.map((x) => x.template))].sort();
  const shown = all.filter(
    (x) =>
      (filter === "live"
        ? !ended(x)
        : filter === "ended"
          ? ended(x)
          : x.state === filter) &&
      (!template || x.template === template) &&
      matches(x, query),
  );

  // Add server is for owners and admins. A viewer gets no New button. Everyone
  // else gets New sandbox, so the button can be named after it.
  const newItems = [
    ...(canUse
      ? [{ label: "New sandbox", icon: <CubeIcon size={14} />, href: "/sandboxes/new" }]
      : []),
    ...(canManage
      ? [{ label: "Add server", icon: <HardDrivesIcon size={14} />, href: "/sandboxes/servers/new" }]
      : []),
  ];
  const newMenu = newItems.length ? (
    <NewButton label="New sandbox" width="w-48" variant="secondary" items={newItems} />
  ) : undefined;

  // Nothing yet: the same empty state as the databases'.
  if (!servers.length && (q.status !== "success" || !all.length))
    return (
      <Page>
        <PageHeader title="Sandboxes" actions={newMenu} />
        <Panel>
          <EmptyState
            icon={CubeIcon}
            title="No sandboxes yet"
            description="Isolated machines on demand, on your own servers."
            action={
              canManage ? (
                <ButtonLink href="/sandboxes/servers/new" size="sm">
                  Add a sandbox server
                </ButtonLink>
              ) : undefined
            }
          />
        </Panel>
      </Page>
    );

  return (
    <Page>
      <PageHeader title="Sandboxes" actions={newMenu} />
      {pending.length ? <PendingServers servers={pending} /> : null}
      {q.status === "success" ? (
        <Usage
          servers={servers}
          running={live.filter((x) => x.state === "running").length}
          paused={live.filter((x) => x.state === "paused").length}
        />
      ) : null}
      {q.status === "error" ? (
        <Panel>
          <ErrorState title="Couldn't load sandboxes" description={q.error} onRetry={q.retry} />
        </Panel>
      ) : q.status === "loading" ? (
        <Panel>
          <p className="px-4 py-8 text-center text-[13px] text-muted-foreground">Loading sandboxes…</p>
        </Panel>
      ) : !all.length ? (
        <Panel>
          <EmptyState
            icon={CubeIcon}
            title="No sandboxes yet"
            action={
              canUse ? (
                <ButtonLink href="/sandboxes/new" size="sm">
                  New sandbox
                </ButtonLink>
              ) : undefined
            }
          />
        </Panel>
      ) : (
        <div className="space-y-2">
          <Panel>
            <FilterBar
              attached
              search={{ value: query, onChange: setQuery, label: "Search sandboxes by name or ID", shortcut: "/" }}
              filtering={!!query.trim() || filter !== "live" || !!template}
              count={`${shown.length} of ${plural(all.length, "sandbox", "sandboxes")}`}
              onClear={() => {
                setQuery("");
                setFilter("live");
                setTemplate("");
              }}
            >
              {/* No "all" choice: it shows the chosen status, in blue off the default. */}
              <FilterChip
                icon={CircleHalfIcon}
                menuLabel="Status"
                label={{ live: "Live", running: "Running", paused: "Paused", ended: "Ended" }[filter]}
                active={filter !== "live"}
                items={[
                  { value: "live", label: `Live (${live.length})` },
                  { value: "running", label: "Running" },
                  { value: "paused", label: "Paused" },
                  { value: "ended", label: "Ended" },
                ]}
                value={filter}
                onChange={(v) => setFilter(v as Filter)}
              />
              <FilterChip
                icon={PackageIcon}
                name="Template"
                items={[{ value: "", label: "All templates" }, ...templates.map((t) => ({ value: t, label: t }))]}
                value={template}
                onChange={setTemplate}
              />
            </FilterBar>
            <SandboxTable
              rows={shown}
              templates={tq.status === "success" ? tq.data.templates : []}
              now={now}
              canUse={canUse}
              onDelete={setDeleting}
            />
          </Panel>
        </div>
      )}
      <ConfirmDialog
        open={!!deleting}
        onClose={() => setDeleting(null)}
        title={`Delete ${deleting?.name ?? "sandbox"}?`}
        description={`Deletes the sandbox ${deleting?.name ?? ""}. Its files are gone for good.`}
        confirmLabel="Delete sandbox"
        onConfirm={() => {
          if (deleting) void act("remove", deleting).then(() => q.retry());
        }}
      />
    </Page>
  );
}

/** Whether a sandbox's name or id has the search text. */
function matches(x: Sandbox, query: string) {
  const q = query.trim().toLowerCase();
  return !q || x.name.toLowerCase().includes(q) || x.id.toLowerCase().includes(q);
}

/** Sandbox servers not running sandboxes yet: Pyo's progress at Hetzner, or the join. */
function PendingServers({ servers }: { servers: SandboxServer[] }) {
  const s = usePyo();
  return (
    <Panel>
      <ul className="list-rows">
        {servers.map((x) => {
          const cloud = s.cloudServers.find((c) => c.sandboxServerId === x.id);
          return (
            <li key={x.id} className="space-y-2.5 px-4 py-3">
              <div className="flex flex-wrap items-center gap-2.5">
                <span className="text-[13.5px] font-medium">{x.name}</span>
                {cloud ? null : <ServerState server={x} />}
              </div>
              {cloud ? (
                <CloudProgress server={cloud} />
              ) : x.state === "refused" ? (
                <p className="text-[12px] text-destructive">{x.error ?? x.summary}</p>
              ) : (
                <>
                  <p className="text-[12px] text-muted-foreground">Waiting for its command to run on the server.</p>
                  {x.proxied ? null : <TailnetLockWait name={x.name} />}
                </>
              )}
            </li>
          );
        })}
      </ul>
    </Panel>
  );
}

/**
 * What the team's connected servers hold for sandboxes now, as they report
 * it, of what they have. A paused sandbox holds none: its memory is saved
 * to disk. (The team's limits count paused ones: limits.rs.)
 */
function Usage({
  servers,
  running,
  paused,
}: {
  servers: SandboxServer[];
  running: number;
  paused: number;
}) {
  const gb = (mib: number) => `${+(mib / 1024).toFixed(1)}`;
  const connected = servers.filter((x) => x.enabled && x.state === "ready");
  const cpus = connected.reduce((n, x) => n + (x.capability?.cpus ?? 0), 0);
  const memoryMib = connected.reduce((n, x) => n + (x.capacity?.memoryTotal ?? 0), 0) / 2 ** 20;
  const cpusUsed = connected.reduce((n, x) => n + (x.capacity?.cpusCommitted ?? 0), 0);
  const memoryUsed = connected.reduce((n, x) => n + (x.capacity?.memoryCommitted ?? 0), 0) / 2 ** 20;
  const offline = servers.filter((x) => x.state === "unreachable").length;
  return (
    <StatGrid cols="grid-cols-2 sm:grid-cols-5">
      <StatTile label="Running" value={running} />
      <StatTile label="Paused" value={paused} />
      <StatTile
        label="Servers"
        value={`${connected.length} connected`}
        sub={offline ? `${offline} unreachable` : undefined}
      />
      <StatTile
        label="CPUs"
        value={`${cpusUsed} of ${cpus}`}
        sub={<Bar value={cpusUsed} max={cpus} />}
      />
      <StatTile
        label="Memory"
        value={`${gb(memoryUsed)} of ${gb(memoryMib)} GB`}
        sub={<Bar value={memoryUsed} max={memoryMib} />}
      />
    </StatGrid>
  );
}

/** A usage bar that fits in a stat tile's line (a span, since the line is one). */
function Bar({ value, max }: { value: number; max: number }) {
  const r = max > 0 ? Math.min(1, value / max) : 0;
  const color = r > 0.9 ? "bg-destructive" : r > 0.75 ? "bg-warning" : "bg-primary";
  return (
    <span className="mt-2 block h-1.5 overflow-hidden rounded-full bg-foreground/10" role="meter" aria-valuemin={0} aria-valuemax={max} aria-valuenow={value}>
      <span className={`block h-full rounded-full ${color}`} style={{ width: `${Math.max(r * 100, r > 0 ? 2 : 0)}%` }} />
    </span>
  );
}

function SandboxTable({
  rows,
  templates,
  now,
  canUse,
  onDelete,
}: {
  rows: Sandbox[];
  templates: SandboxTemplate[];
  now: number;
  canUse: boolean;
  onDelete: (x: Sandbox) => void;
}) {
  const navigate = useNavigate();
  const desktopOf = useDesktopNotes(
    rows.filter((x) => x.state === "running" && isDesktop(templateOf(x, templates))),
  );
  const open = (x: Sandbox, tab?: "terminal") =>
    void navigate({
      to: "/$team/sandboxes/$sandboxId",
      params: { team: currentSlug(), sandboxId: x.id },
      search: tab ? { tab } : {},
    });
  return (
    <Table>
      <thead>
        <tr>
          <Th>Name</Th>
          <Th>Template</Th>
          <Th>Status</Th>
          <Th>CPU and memory</Th>
          <Th>Age</Th>
          <Th>Time left</Th>
          <Th>Created by</Th>
          <Th className="w-10">
            <span className="sr-only">Actions</span>
          </Th>
        </tr>
      </thead>
      <tbody>
        {rows.map((x) => (
          <Tr key={x.id} onClick={() => open(x)}>
            <Td className="max-w-56">
              <span className="block truncate font-medium">{x.name}</span>
              <span className="block truncate font-mono text-[11.5px] text-muted-foreground">{x.id}</span>
            </Td>
            <Td>
              <Tooltip content={<TemplateTip template={templateOf(x, templates)} />} focusable={false}>
                <span className="flex min-w-0 cursor-pointer items-center gap-2">
                  <TemplateMark template={templateOf(x, templates)} size="sm" />
                  <span className="truncate">{x.template}</span>
                </span>
              </Tooltip>
            </Td>
            <Td>
              <SandboxStatus state={x.state} sandbox={x} />
              {x.serverNeedsUpdate && !ended(x) ? (
                <p className="text-[12px] text-muted-foreground">{NEEDS_UPDATE}</p>
              ) : null}
            </Td>
            <Td className="tabular-nums text-muted-foreground"><Facts parts={sizeParts(x.cpus, x.memoryMib)} /></Td>
            <Td className="text-muted-foreground">{timeAgo(x.createdAt, now)}</Td>
            <Td className="tabular-nums text-muted-foreground">
              {ended(x) ? "—" : x.expiresAt === null ? "No limit" : (timeLeft(x.expiresAt, now) ?? "Ending")}
            </Td>
            <Td className="max-w-40 truncate text-muted-foreground">{x.createdBy ?? "—"}</Td>
            <Td>
              <div className="flex items-center justify-end gap-0.5" onClick={(e) => e.stopPropagation()}>
                {canUse && x.state === "running" && isDesktop(templateOf(x, templates)) ? (
                  <Tooltip content={desktopOf(x) ?? "Desktop"} focusable={false}>
                    <Button
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7"
                      aria-label={`Desktop for ${x.name}`}
                      disabled={!!desktopOf(x)}
                      onClick={() => void openDesktop(x.id, { name: x.name })}
                    >
                      <MonitorIcon size={16} />
                    </Button>
                  </Tooltip>
                ) : null}
                {canUse && x.state === "running" && isDesktop(templateOf(x, templates)) ? (
                  <Tooltip content={desktopOf(x) ?? "Browser"} focusable={false}>
                    <Button
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7"
                      aria-label={`Browser in ${x.name}`}
                      disabled={!!desktopOf(x)}
                      onClick={() => void openDesktop(x.id, { app: "chromium", name: x.name })}
                    >
                      <BrandMark icon={siGooglechrome} size={15} tone="mono" />
                    </Button>
                  </Tooltip>
                ) : null}
                {canUse && x.state === "running" ? (
                  <Tooltip content="Terminal" focusable={false}>
                    <Button
                      variant="ghost"
                      size="icon"
                      className="h-7 w-7"
                      aria-label={`Terminal for ${x.name}`}
                      onClick={() => open(x, "terminal")}
                    >
                      <TerminalWindowIcon size={16} />
                    </Button>
                  </Tooltip>
                ) : null}
                <Menu
                  label={`Actions for ${x.name}`}
                  items={[
                    { label: "Open", icon: <ArrowSquareOutIcon size={14} />, onSelect: () => open(x) },
                    ...(canUse && !ended(x)
                      ? [
                          x.state === "paused"
                            ? { label: "Resume", icon: <PlayIcon size={14} />, onSelect: () => void act("resume", x) }
                            : {
                                label: "Pause",
                                icon: <PauseIcon size={14} />,
                                disabled: x.state !== "running",
                                onSelect: () => void act("pause", x),
                              },
                          {
                            label: "Delete",
                            icon: <TrashIcon size={14} />,
                            danger: true,
                            onSelect: () => onDelete(x),
                          },
                        ]
                      : []),
                  ]}
                  trigger={(t) => (
                    <Button {...t} variant="ghost" size="icon" className="h-7 w-7">
                      <DotsThreeIcon size={16} weight="bold" />
                    </Button>
                  )}
                />
              </div>
            </Td>
          </Tr>
        ))}
        {!rows.length ? (
          <tr>
            <Td colSpan={8} className="py-8 text-center text-muted-foreground">
              No sandboxes match.
            </Td>
          </tr>
        ) : null}
      </tbody>
    </Table>
  );
}
