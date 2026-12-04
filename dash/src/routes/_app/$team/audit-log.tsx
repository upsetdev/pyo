import {
  ArrowRightIcon,
  BrowserIcon,
  CalendarBlankIcon,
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
  XIcon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { Badge } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { Sheet } from "~/components/ui/Dialog";
import { Select } from "~/components/ui/Field";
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

/** A date field inside the range pill: no box of its own. The browser's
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
      <div className="flex flex-wrap items-center gap-1.5 rounded-xl bg-muted p-1.5">
        <Select
          className="!h-8 w-40 !text-[12.5px]"
          value={person}
          onChange={(e) => setPerson(e.target.value)}
          aria-label="Person"
          heading="Person"
        >
          <option value="">Everyone</option>
          {page?.people.map((p) => (
            <option key={p.id} value={p.id}>
              {p.name || p.email}
            </option>
          ))}
          <option value="pyo">Pyo</option>
        </Select>
        <Select
          className="!h-8 w-44 !text-[12.5px]"
          value={kind}
          onChange={(e) => setKind(e.target.value)}
          aria-label="Action"
          heading="Action"
        >
          <option value="">All actions</option>
          {Object.entries(KINDS).map(([k, v]) => (
            <option key={k} value={k}>
              {v}
            </option>
          ))}
        </Select>
        <div className="flex h-8 items-center gap-1 rounded-full border border-input bg-field pl-3 pr-2 text-[12.5px] shadow-field transition-colors focus-within:border-primary focus-within:ring-[3px] focus-within:ring-primary/20 hover:border-input-hover">
          <CalendarBlankIcon size={13} className="shrink-0 text-muted-foreground" aria-hidden />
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
        {filtered ? (
          <Button
            size="xs"
            variant="ghost"
            className="ml-auto"
            onClick={() => {
              setPerson("");
              setKind("");
              setFrom("");
              setTo("");
            }}
          >
            <XIcon size={12} /> Clear
          </Button>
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
