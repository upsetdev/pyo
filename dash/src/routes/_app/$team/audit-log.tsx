import {
  ArrowRightIcon,
  BrowserIcon,
  CalendarBlankIcon,
  CaretDownIcon,
  CheckIcon,
  CheckCircleIcon,
  DesktopIcon,
  HashIcon,
  LightningIcon,
  MapPinIcon,
  TargetIcon,
  UserIcon,
  XCircleIcon,
  ClockIcon,
  CursorClickIcon,
  DownloadSimpleIcon,
  GearSixIcon,
  type Icon,
  KeyIcon,
  ListMagnifyingGlassIcon,
  LockSimpleIcon,
  SparkleIcon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Badge } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { Sheet } from "~/components/ui/Dialog";
import { Menu } from "~/components/ui/Menu";
import { Footnotes, Group, GroupedPage, Row, Section } from "~/components/ui/Grouped";
import { ErrorState } from "~/components/ui/Panel";
import { CopyButton } from "~/components/ui/Table";
import { audit, type AuditFilter, type AuditPage } from "~/lib/pyo/backend";
import { dateTime } from "~/lib/pyo/format";
import { usePyo } from "~/lib/pyo/store";
import type { AuditEvent } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

// Who did what in the team, when and from where (audit.rs), for its owners
// and admins: filtered by person, kind of action and dates, and downloaded
// as CSV. Read from the API page by page, not from the snapshot.
export const Route = createFileRoute("/_app/$team/audit-log")({
  head: () => ({ meta: seo({ title: "Audit log" }) }),
  component: AuditLogPage,
});

/** Kinds of action, by the start of their name. */
const KINDS: Record<string, string> = {
  auth: "Sign-ins and two-factor",
  api_key: "API keys",
  member: "Members",
  secret: "Secrets shown",
  team: "Team settings",
  settings: "Installation settings",
  service: "Services",
  deployment: "Deployments",
  domain: "Domains",
  database: "Databases",
  cluster: "Clusters",
  server: "Servers",
};

const VIA: Record<AuditEvent["via"], string> = {
  dashboard: "Dashboard",
  api: "API key",
  mcp: "Assistant",
  system: "Pyo",
};

const VIA_ICONS: Record<AuditEvent["via"], Icon> = {
  dashboard: BrowserIcon,
  api: KeyIcon,
  mcp: SparkleIcon,
  system: GearSixIcon,
};

/** Entries by the day they happened, newest first, each with its label. */
function byDay(events: AuditEvent[]): [string, AuditEvent[]][] {
  const out = new Map<string, AuditEvent[]>();
  const today = new Date();
  const yesterday = new Date(Date.now() - 86_400_000);
  const same = (a: Date, b: Date) => a.toDateString() === b.toDateString();
  for (const e of events) {
    const d = new Date(e.at);
    const label = same(d, today)
      ? "Today"
      : same(d, yesterday)
        ? "Yesterday"
        : d.toLocaleDateString(undefined, {
            weekday: "short",
            day: "numeric",
            month: "short",
            ...(d.getFullYear() === today.getFullYear() ? {} : { year: "numeric" }),
          });
    out.set(label, [...(out.get(label) ?? []), e]);
  }
  return [...out];
}

/** YYYY-MM-DD, `days` ago in this browser's time zone (0: today). */
function daysAgo(days: number): string {
  const d = new Date(Date.now() - days * 86_400_000);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

/** The When menu's ranges: each from a day until now. */
const RANGES: { id: string; label: string; from: () => string }[] = [
  { id: "any", label: "Any time", from: () => "" },
  { id: "today", label: "Today", from: () => daysAgo(0) },
  { id: "7", label: "Last 7 days", from: () => daysAgo(6) },
  { id: "30", label: "Last 30 days", from: () => daysAgo(29) },
  { id: "90", label: "Last 90 days", from: () => daysAgo(89) },
];

const shortDate = (s: string) =>
  new Date(`${s}T00:00:00`).toLocaleDateString(undefined, { day: "numeric", month: "short" });

/** What the Person chip says. */
function personLabel(person: string, people: { id: string; name: string; email: string }[]): string {
  if (!person) return "Everyone";
  if (person === "pyo") return "Pyo";
  const p = people.find((x) => x.id === person);
  return p ? p.name || p.email : "Someone";
}

/** What the When chip says: a range's name, or its dates. */
function rangeLabel(from: string, to: string, custom: boolean): string {
  if (!from && !to) return custom ? "Custom range" : "Any time";
  const preset = !to && !custom ? RANGES.find((r) => r.from() === from) : undefined;
  if (preset) return preset.label;
  if (from && to) return `${shortDate(from)} – ${shortDate(to)}`;
  return from ? `Since ${shortDate(from)}` : `Until ${shortDate(to)}`;
}

/** A filter as a small pill that opens its choices; blue while it filters. */
function FilterChip({
  icon: IconCmp,
  label,
  active,
  menuLabel,
  items,
  value,
  onChange,
}: {
  icon: Icon;
  label: string;
  active: boolean;
  menuLabel: string;
  items: { value: string; label: string }[];
  value: string;
  onChange: (v: string) => void;
}) {
  return (
    <Menu
      label={menuLabel}
      align="start"
      width="w-60"
      items={items.map((i) => ({
        label: i.label,
        current: i.value === value,
        icon: i.value === value ? <CheckIcon size={13} weight="bold" className="text-primary" /> : <span className="w-[13px]" />,
        onSelect: () => onChange(i.value),
      }))}
      trigger={(t) => (
        <button
          {...t}
          type="button"
          className={`inline-flex h-7 max-w-[220px] items-center gap-1.5 rounded-full px-2.5 text-[12px] font-medium transition-colors ${
            active ? "bg-primary/15 text-primary hover:bg-primary/20" : "bg-muted text-muted-foreground hover:bg-accent hover:text-foreground"
          }`}
        >
          <IconCmp size={13} className="shrink-0" />
          <span className="truncate">{label}</span>
          <CaretDownIcon size={10} weight="bold" className="shrink-0 opacity-70" />
        </button>
      )}
    />
  );
}

/** A date field of the custom range: no box of its own. The browser's
 * calendar icon follows the theme (color-scheme on the root). */
const DATE =
  "w-[118px] bg-transparent text-foreground outline-none [&::-webkit-calendar-picker-indicator]:cursor-pointer [&::-webkit-calendar-picker-indicator]:opacity-50 hover:[&::-webkit-calendar-picker-indicator]:opacity-90";

/** "14:05", in the visitor's own clock. */
const clockTime = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** "Firefox on macOS", from a User-Agent. */
function browserOf(ua: string): string {
  if (!ua) return "";
  const browser = /Edg\//.test(ua)
    ? "Edge"
    : /OPR\//.test(ua)
      ? "Opera"
      : /Firefox\//.test(ua)
        ? "Firefox"
        : /Chrome\//.test(ua)
          ? "Chrome"
          : /Safari\//.test(ua)
            ? "Safari"
            : /^curl\//.test(ua)
              ? "curl"
              : /^pyo\//i.test(ua)
                ? "Pyo CLI"
                : ua.split(/[\s/]/)[0];
  const os = /Windows/.test(ua)
    ? "Windows"
    : /iPhone|iPad/.test(ua)
      ? "iOS"
      : /Mac OS X|Macintosh/.test(ua)
        ? "macOS"
        : /Android/.test(ua)
          ? "Android"
          : /Linux/.test(ua)
            ? "Linux"
            : "";
  return os ? `${browser} on ${os}` : browser;
}

const day = (s: string, end = false) =>
  s ? new Date(`${s}T${end ? "23:59:59.999" : "00:00:00"}`).getTime() : undefined;

function AuditLogPage() {
  const s = usePyo();
  const team = s.teams.find((t) => t.id === s.currentTeamId);
  const role = s.members.find(
    (m) => m.teamId === s.currentTeamId && m.email === s.user.email,
  )?.role;
  const allowed = role === "owner" || role === "admin";
  const [person, setPerson] = useState("");
  const [kind, setKind] = useState("");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  // The custom range's dates are showing (picked from the When menu).
  const [custom, setCustom] = useState(false);
  const [page, setPage] = useState<AuditPage | null>(null);
  const [error, setError] = useState("");
  const [more, setMore] = useState(false);
  const [open, setOpen] = useState<AuditEvent | null>(null);
  const [tries, setTries] = useState(0);
  const filter: AuditFilter = {
    person: person || undefined,
    action: kind || undefined,
    from: day(from),
    to: day(to, true),
  };
  const key = JSON.stringify(filter);

  useEffect(() => {
    if (!team || !allowed) return;
    let live = true;
    setError("");
    audit
      .list(team.id, filter)
      .then((p) => live && setPage(p))
      .catch((e) => live && setError(e instanceof Error ? e.message : "Couldn't load the audit log."));
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [team?.id, allowed, key, tries]);

  async function loadMore() {
    if (!team || !page?.next) return;
    setMore(true);
    try {
      const next = await audit.list(team.id, filter, page.next);
      setPage({ ...next, events: [...page.events, ...next.events] });
    } catch (e) {
      setError(e instanceof Error ? e.message : "Couldn't load more.");
    }
    setMore(false);
  }

  if (!allowed)
    return (
      <GroupedPage title="Audit log">
        <Group>
          <Row icon={LockSimpleIcon} title="For owners and admins" subtitle="Ask an owner or admin of this team." />
        </Group>
      </GroupedPage>
    );

  const filtered = !!(person || kind || from || to);
  const days = page ? byDay(page.events) : [];
  return (
    <GroupedPage
      title="Audit log"
      actions={
        team ? (
          <a
            href={audit.csvHref(team.id, filter)}
            download
            className="inline-flex h-7 items-center gap-1.5 rounded-full border border-border bg-background px-3 text-[12px] font-medium transition-colors hover:bg-accent"
          >
            <DownloadSimpleIcon size={12} />
            CSV
          </a>
        ) : null
      }
    >
      <div className="space-y-2">
        <div className="flex flex-wrap items-center gap-1.5">
          <FilterChip
            icon={UserIcon}
            label={personLabel(person, page?.people ?? [])}
            active={!!person}
            menuLabel="Person"
            items={[
              { value: "", label: "Everyone" },
              ...(page?.people ?? []).map((p) => ({ value: p.id, label: p.name || p.email })),
              { value: "pyo", label: "Pyo" },
            ]}
            value={person}
            onChange={setPerson}
          />
          <FilterChip
            icon={LightningIcon}
            label={kind ? KINDS[kind] : "All actions"}
            active={!!kind}
            menuLabel="Action"
            items={[{ value: "", label: "All actions" }, ...Object.entries(KINDS).map(([value, label]) => ({ value, label }))]}
            value={kind}
            onChange={setKind}
          />
          <FilterChip
            icon={CalendarBlankIcon}
            label={rangeLabel(from, to, custom)}
            active={!!(from || to)}
            menuLabel="When"
            items={[
              ...RANGES.map((r) => ({ value: r.id, label: r.label })),
              { value: "custom", label: "Custom range…" },
            ]}
            value={custom ? "custom" : (RANGES.find((r) => r.from() === from && !to)?.id ?? (from || to ? "custom" : "any"))}
            onChange={(id) => {
              if (id === "custom") {
                setCustom(true);
                return;
              }
              const r = RANGES.find((x) => x.id === id);
              setCustom(false);
              setFrom(r ? r.from() : "");
              setTo("");
            }}
          />
          {filtered || custom ? (
            <button
              type="button"
              onClick={() => {
                setPerson("");
                setKind("");
                setFrom("");
                setTo("");
                setCustom(false);
              }}
              className="ml-1 text-[12px] text-muted-foreground transition-colors hover:text-foreground"
            >
              Clear
            </button>
          ) : null}
        </div>
        {custom ? (
          <div className="inline-flex h-8 items-center gap-1.5 rounded-full bg-muted px-3 text-[12px]">
            <input
              type="date"
              aria-label="From"
              value={from}
              max={to || undefined}
              onChange={(e) => setFrom(e.target.value)}
              className={DATE}
            />
            <ArrowRightIcon size={11} className="shrink-0 text-muted-foreground" aria-hidden />
            <input
              type="date"
              aria-label="To"
              value={to}
              min={from || undefined}
              onChange={(e) => setTo(e.target.value)}
              className={DATE}
            />
          </div>
        ) : null}
      </div>
      {error ? (
        <Group>
          <ErrorState title={error} onRetry={() => setTries((n) => n + 1)} />
        </Group>
      ) : !page ? (
        <Group>
          <p className="px-4 py-8 text-center text-[13px] text-muted-foreground">Loading…</p>
        </Group>
      ) : !page.events.length ? (
        <Group>
          <Row icon={ListMagnifyingGlassIcon} title={filtered ? "Nothing matches" : "Nothing yet"} />
        </Group>
      ) : (
        days.map(([label, events]) => (
          <Section key={label} label={label}>
            <Group>
              {events.map((e) => (
                <Row
                  key={e.id}
                  icon={VIA_ICONS[e.via]}
                  title={
                    <span className="flex items-center gap-2">
                      {e.outcome === "failed" ? <Badge tone="danger">Failed</Badge> : null}
                      <span className="truncate">{e.title}</span>
                    </span>
                  }
                  subtitle={[e.actor.name, e.key ? `${VIA[e.via]} · ${e.key}` : VIA[e.via], e.ip, browserOf(e.userAgent)]
                    .filter(Boolean)
                    .join(" · ")}
                  right={
                    <span className="text-[12px] tabular-nums text-muted-foreground" title={dateTime(e.at)}>
                      {clockTime(e.at)}
                    </span>
                  }
                  onClick={() => setOpen(e)}
                />
              ))}
            </Group>
          </Section>
        ))
      )}
      {page?.next ? (
        <div className="flex justify-center">
          <Button size="xs" variant="secondary" disabled={more} onClick={loadMore}>
            {more ? "Loading…" : "Load more"}
          </Button>
        </div>
      ) : null}
      {page ? (
        <Footnotes
          items={[
            {
              icon: ClockIcon,
              text: `Kept ${page.days} days.${page.ips === "none" ? " Addresses aren't kept." : page.ips === "anonymized" ? " Addresses are anonymized." : ""}`,
            },
            { icon: CursorClickIcon, text: "Select an entry to see all its details." },
          ]}
        />
      ) : null}
      <Sheet
        open={!!open}
        onClose={() => setOpen(null)}
        title={open?.title ?? ""}
        description={open ? dateTime(open.at) : undefined}
        bare
      >
        {open ? (
          <>
            <Section label="What">
              <Group>
                <Row
                  iconNode={
                    open.outcome === "failed" ? (
                      <XCircleIcon size={15} weight="fill" className="text-destructive" />
                    ) : (
                      <CheckCircleIcon size={15} weight="fill" className="text-success" />
                    )
                  }
                  title={open.outcome === "failed" ? "Failed" : "Done"}
                  subtitle="Result"
                />
                <Row
                  icon={LightningIcon}
                  title={<span className="font-mono text-[12px]">{open.action}</span>}
                  subtitle="Action"
                />
                {open.target.label ? <Row icon={TargetIcon} title={open.target.label} subtitle="Target" /> : null}
              </Group>
            </Section>
            <Section label="Who">
              <Group>
                <Row icon={UserIcon} title={open.actor.name} subtitle={open.actor.email || "Person"} />
                <Row icon={VIA_ICONS[open.via]} title={VIA[open.via]} subtitle={open.key ? `Key ${open.key}` : "How"} />
              </Group>
            </Section>
            <Section label="From">
              <Group>
                <Row
                  icon={MapPinIcon}
                  title={open.ip ? <span className="font-mono text-[12px]">{open.ip}</span> : "Not kept"}
                  subtitle="Address"
                />
                {open.userAgent ? (
                  <Row icon={DesktopIcon} title={browserOf(open.userAgent)} subtitle="Browser">
                    <p className="break-all pl-11 font-mono text-[11px] leading-relaxed text-muted-foreground">
                      {open.userAgent}
                    </p>
                  </Row>
                ) : null}
              </Group>
            </Section>
            <Section>
              <Group>
                <Row
                  icon={HashIcon}
                  title={<span className="font-mono text-[12px]">{open.id}</span>}
                  subtitle="Entry ID"
                  right={<CopyButton value={open.id} label="Copy entry ID" />}
                />
              </Group>
            </Section>
          </>
        ) : null}
      </Sheet>
    </GroupedPage>
  );
}
