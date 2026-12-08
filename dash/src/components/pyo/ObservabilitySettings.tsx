import {
  ArrowLineUpIcon,
  ChartBarIcon,
  ChartLineUpIcon,
  ClockCounterClockwiseIcon,
  FingerprintIcon,
  GaugeIcon,
  HammerIcon,
  InfoIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  PulseIcon,
  UsersIcon,
  type Icon,
} from "@phosphor-icons/react";
import { useId, useState } from "react";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { Select, Switch } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import { REQUEST_LOG_MAX_DAYS } from "~/lib/pyo/requestLogs";
import { withinLimit } from "~/lib/pyo/teamObservability";
import type { IpMode, QueryStrings, Retention } from "~/lib/pyo/types";

// Observability on or off (installation-wide; a new install on a small
// server starts with it off), the defaults and limits teams choose within
// for visitors' IP addresses and query strings (each team picks in Team ›
// Settings › Observability), and how long analytics, metrics and build
// logs are kept (a team can keep its analytics shorter in its settings).
// Countries, cities and unique visitors work in every mode: they're worked
// out when each request comes in, then the address is dropped or kept.

export const MODES: { value: IpMode; label: string; hint: string }[] = [
  {
    value: "none",
    label: "Don't store",
    hint: "Recommended. Keeps nothing that identifies a visitor.",
  },
  {
    value: "anonymized",
    label: "Anonymized",
    hint: "Last part removed.",
  },
  {
    value: "full",
    label: "Full",
    // Addresses stay with the requests on each cluster, never longer.
    hint: `Kept with each team's request logs, up to ${REQUEST_LOG_MAX_DAYS} days. May need consent under laws like GDPR.`,
  },
];

const QUERY_STRINGS: { value: QueryStrings; label: string }[] = [
  { value: "keep", label: "Keep" },
  { value: "names", label: "Names only" },
  { value: "none", label: "Don't keep" },
];

const READ_ONLY = "Only the installation's admin can change this.";

export function ObservabilitySettingsSection() {
  const s = usePyo();
  const { ipMode: current, enabled, small, retention } = s.observabilitySettings;
  const admin = !!s.user.isAdmin;
  // Only the installation's admins get these, and only they open this page.
  if (!current || !retention) return null;
  // The server's memory now, against the setting: a hint, never a change.
  const hint =
    small === true && enabled
      ? "This server has under 3.5 GB of memory. Turning observability off saves about 150 MB."
      : small === false && !enabled
        ? "This server now has at least 3.5 GB of memory, enough for observability."
        : undefined;
  const note = admin ? [] : [{ icon: LockSimpleIcon, text: READ_ONLY }];
  return (
    <>
      <Section label="Collection" icon={PulseIcon}>
        <Group>
          <Row
            icon={ChartBarIcon}
            title="Observability"
            subtitle="Analytics, logs and usage history for every team."
            right={
              <Switch
                ariaLabel="Observability"
                checked={enabled}
                disabled={!admin}
                onChange={async (on) => {
                  if (await api.setObservability(on))
                    toast({ title: on ? "Observability on" : "Observability off" });
                }}
              />
            }
          />
        </Group>
        <Footnotes items={[...(hint ? [{ icon: InfoIcon, text: hint }] : []), ...note]} />
      </Section>
      <VisitorsSection
        key={JSON.stringify([
          current,
          s.observabilitySettings.maxIpMode,
          s.observabilitySettings.queryStrings,
          s.observabilitySettings.maxQueryStrings,
        ])}
        saved={{
          ipMode: current,
          maxIpMode: s.observabilitySettings.maxIpMode ?? current,
          queryStrings: s.observabilitySettings.queryStrings ?? "keep",
          maxQueryStrings: s.observabilitySettings.maxQueryStrings ?? "keep",
        }}
        admin={admin}
        note={note}
      />
      <RetentionSection saved={retention} admin={admin} note={note} />
    </>
  );
}

type Note = { icon: Icon; text: string }[];

type Visitors = {
  ipMode: IpMode;
  maxIpMode: IpMode;
  queryStrings: QueryStrings;
  maxQueryStrings: QueryStrings;
};

const ABOVE_LIMIT = "The default can't be above the limit.";

/**
 * What teams keep of visitors: a default, and the most a team may pick.
 * The four are saved together, since each default is checked against its
 * limit.
 */
function VisitorsSection({ saved, admin, note }: { saved: Visitors; admin: boolean; note: Note }) {
  const [v, setV] = useState(saved);
  const id = useId();
  const dirty = (Object.keys(saved) as (keyof Visitors)[]).some((k) => v[k] !== saved[k]);
  const ipError = withinLimit(v.ipMode, v.maxIpMode) ? undefined : ABOVE_LIMIT;
  const queryError = withinLimit(v.queryStrings, v.maxQueryStrings) ? undefined : ABOVE_LIMIT;
  const select = <K extends keyof Visitors>(
    key: K,
    label: string,
    options: { value: Visitors[K]; label: string }[],
    error?: string,
  ) => (
    <Select
      aria-label={label}
      aria-invalid={error ? true : undefined}
      aria-describedby={error ? `${id}-${key}` : undefined}
      className="w-40"
      value={v[key]}
      disabled={!admin}
      onChange={(e) => setV({ ...v, [key]: e.target.value as Visitors[K] })}
    >
      {options.map((o) => (
        <option key={o.value} value={o.value}>
          {o.label}
        </option>
      ))}
    </Select>
  );
  /** A default's line: what's wrong with it, or what it's for. */
  const line = (key: keyof Visitors, error: string | undefined, text: string) =>
    error ? (
      <span id={`${id}-${key}`} className="text-destructive">
        {error}
      </span>
    ) : (
      text
    );
  const title = (text: string, kind: "default" | "limit") => (
    <LabelRow>
      {text}
      <Badge>{kind}</Badge>
    </LabelRow>
  );
  return (
    <Section label="Visitors" icon={UsersIcon}>
      <Group>
        <Row
          icon={FingerprintIcon}
          title={title("IP addresses", "default")}
          subtitle={line("ipMode", ipError, "For teams that haven't chosen.")}
          right={select("ipMode", "Default IP addresses", MODES, ipError)}
        />
        <Row
          icon={ArrowLineUpIcon}
          title={title("IP addresses", "limit")}
          subtitle="The most a team can choose."
          right={select("maxIpMode", "IP address limit", MODES)}
        >
          <p className="text-[12px] text-muted-foreground">
            {MODES.find((m) => m.value === v.maxIpMode)?.hint}
          </p>
        </Row>
        <Row
          icon={LinkSimpleIcon}
          title={title("Query strings", "default")}
          subtitle={line("queryStrings", queryError, "Passwords and tokens are always hidden.")}
          right={select("queryStrings", "Default query strings", QUERY_STRINGS, queryError)}
        />
        <Row
          icon={ArrowLineUpIcon}
          title={title("Query strings", "limit")}
          subtitle="The most a team can choose."
          right={select("maxQueryStrings", "Query string limit", QUERY_STRINGS)}
        />
      </Group>
      {admin && dirty ? (
        <SaveBar
          disabled={!!ipError || !!queryError}
          onDiscard={() => setV(saved)}
          onSave={async () => {
            if (await api.saveObservabilitySettings(v)) toast({ title: "Visitor settings saved" });
          }}
        />
      ) : null}
      <Footnotes items={note} />
    </Section>
  );
}

const ANALYTICS_MONTHS = [3, 6, 12, 24];
const METRICS_DAYS = [7, 14, 30, 60, 90];
const BUILD_LOG_DAYS = [30, 60, 90, 180, 365];
const months = (n: number) => `${n} months`;
const days = (n: number) => `${n} days`;

/** How long the installation keeps analytics, metrics and build logs. Each saves when changed. */
/**
 * How long each kind is kept. A shorter pick deletes what's older, so
 * nothing is saved until Save.
 */
function RetentionSection({ saved, admin, note }: { saved: Retention; admin: boolean; note: Note }) {
  const [r, setR] = useState(saved);
  const [busy, setBusy] = useState(false);
  const dirty = (Object.keys(saved) as (keyof Retention)[]).some((k) => r[k] !== saved[k]);
  const row = (
    icon: Icon,
    title: string,
    subtitle: string,
    key: keyof Retention,
    choices: number[],
    text: (n: number) => string,
  ) => (
    <Row
      icon={icon}
      title={title}
      subtitle={subtitle}
      right={
        <Select
          aria-label={`${title} retention`}
          className="w-40"
          value={String(r[key])}
          disabled={!admin}
          onChange={(e) => setR({ ...r, [key]: Number(e.target.value) })}
        >
          {[...new Set([...choices, saved[key]])]
            .sort((a, b) => a - b)
            .map((n) => (
              <option key={n} value={n}>
                {text(n)}
              </option>
            ))}
        </Select>
      }
    />
  );
  return (
    <Section label="Retention" icon={ClockCounterClockwiseIcon}>
      <Group>
        {row(ChartLineUpIcon, "Analytics", "Teams can keep less.", "analyticsMonths", ANALYTICS_MONTHS, months)}
        {row(GaugeIcon, "Metrics", "Servers, services and databases.", "metricsDays", METRICS_DAYS, days)}
        {row(HammerIcon, "Build logs", "Builds and deploys.", "buildLogDays", BUILD_LOG_DAYS, days)}
      </Group>
      {admin && dirty ? (
        <SaveBar
          disabled={busy}
          onDiscard={() => setR(saved)}
          onSave={async () => {
            setBusy(true);
            const ok = await api.saveRetentionSettings(r);
            setBusy(false);
            if (ok) toast({ title: "Retention saved" });
          }}
        />
      ) : null}
      <Footnotes items={note} />
    </Section>
  );
}
