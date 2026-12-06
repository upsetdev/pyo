import {
  CalendarBlankIcon,
  ChartBarIcon,
  ChartLineUpIcon,
  ClockIcon,
  FingerprintIcon,
  HardDrivesIcon,
  InfoIcon,
  LinkSimpleIcon,
  ListBulletsIcon,
  LockSimpleIcon,
  PulseIcon,
  UsersIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { Select, Switch } from "~/components/ui/Field";
import { Footnotes, Group, Row, Section } from "~/components/ui/Grouped";
import { api, currentTeam, isTeamAdmin, roleIn, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import { REQUEST_LOG_DAYS } from "~/lib/pyo/requestLogs";
import { withinLimit } from "~/lib/pyo/teamObservability";
import type { IpMode, QueryStrings, Team } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

// A team's observability: what its servers collect and keep, within the
// installation's limits (teamobs.rs in the API). Everything comes with the
// snapshot, so the page renders once with the right options. Owners and
// admins change it, and each change saves at once. Everyone else sees the
// values.

export const Route = createFileRoute("/_app/$team/settings/observability")({
  head: () => ({ meta: seo({ title: "Observability" }) }),
  component: () => {
    const ws = currentTeam(usePyo());
    return ws ? <TeamObservability key={ws.id} ws={ws} /> : null;
  },
});

/** Under a choice whose options above the installation's limit are disabled. */
const MORE = "Your installation's admin can allow more.";

/** Shown to members who can't change the settings. */
const READ_ONLY = "An owner or admin can change these.";

const IP_MODES: { value: IpMode; label: string; hint: string }[] = [
  { value: "none", label: "Don't store", hint: "Keeps nothing that identifies a visitor." },
  { value: "anonymized", label: "Anonymized", hint: "The last part of each address is removed." },
  { value: "full", label: "Full", hint: "May need consent under laws like GDPR." },
];

const QUERY_STRINGS: { value: QueryStrings; label: string }[] = [
  { value: "keep", label: "Keep" },
  { value: "names", label: "Names only" },
  { value: "none", label: "Don't keep" },
];

const SIZES = [500, 1024, 2048, 5120, 10240];
const sizeLabel = (mb: number) => (mb < 1024 ? `${mb} MB` : `${mb / 1024} GB`);
const ANALYTICS_MONTHS = [3, 6, 12];

function TeamObservability({ ws }: { ws: Team }) {
  const s = usePyo();
  const admin = isTeamAdmin(roleIn(s, ws.id));
  const now = ws.observability;
  const limits = ws.observabilityLimits;
  const installationOn = s.observabilitySettings.enabled;
  // An API older than this page sends neither: nothing to show.
  if (!now || !limits) return null;
  const save = async (change: Parameters<typeof api.setTeamObservability>[1], title: string) => {
    if (await api.setTeamObservability(ws.id, change)) toast({ title });
  };
  const logs = ws.preferences.requestLogs ?? { maxMb: 1024, maxDays: 7 };
  const installation = ws.analyticsMonthsLimit;
  const months = installation ? Math.min(ws.analyticsMonths ?? installation, installation) : 0;
  const ip = IP_MODES.find((m) => m.value === now.ipMode);

  return (
    <>
      <Section label="Collection" icon={PulseIcon}>
        <Group>
          <Row
            icon={ChartBarIcon}
            title="Observability"
            subtitle={
              now.on
                ? "Analytics, request logs and usage history for this team."
                : "Pyo stops collecting for your team. History is kept."
            }
            right={
              <Switch
                ariaLabel="Observability"
                checked={now.on}
                disabled={!admin}
                onChange={(on) => void save({ enabled: on }, on ? "Observability on" : "Observability off")}
              />
            }
          />
          <Row
            icon={ListBulletsIcon}
            title="Request logs"
            subtitle="Every request, kept on your servers."
            right={
              <Switch
                ariaLabel="Request logs"
                checked={now.requestLogs}
                disabled={!admin || !now.on}
                onChange={(on) => void save({ requestLogs: on }, on ? "Request logs on" : "Request logs off")}
              />
            }
          />
        </Group>
        <Footnotes
          items={[
            ...(installationOn ? [] : [{ icon: WarningIcon, text: "Observability is off for this installation." }]),
            ...(admin ? [] : [{ icon: LockSimpleIcon, text: READ_ONLY }]),
          ]}
        />
      </Section>

      <Section label="Visitors" icon={UsersIcon}>
        <Group>
          <Row
            icon={FingerprintIcon}
            title="IP addresses"
            subtitle={ip?.hint}
            right={
              <Select
                aria-label="IP addresses"
                className="w-40"
                value={now.ipMode}
                disabled={!admin}
                onChange={(e) => {
                  const m = IP_MODES.find((x) => x.value === e.target.value);
                  if (m) void save({ ipMode: m.value }, `IP addresses: ${m.label.toLowerCase()}`);
                }}
              >
                {IP_MODES.map((m) => (
                  <option key={m.value} value={m.value} disabled={!withinLimit(m.value, limits.ipMode)}>
                    {m.label}
                  </option>
                ))}
              </Select>
            }
          />
          <Row
            icon={LinkSimpleIcon}
            title="Query strings"
            subtitle="Passwords and tokens are always hidden."
            right={
              <Select
                aria-label="Query strings"
                className="w-40"
                value={now.queryStrings}
                disabled={!admin}
                onChange={(e) => {
                  const q = e.target.value as QueryStrings;
                  const label = QUERY_STRINGS.find((x) => x.value === q)?.label ?? q;
                  void save({ queryStrings: q }, `Query strings: ${label.toLowerCase()}`);
                }}
              >
                {QUERY_STRINGS.map((q) => (
                  <option key={q.value} value={q.value} disabled={!withinLimit(q.value, limits.queryStrings)}>
                    {q.label}
                  </option>
                ))}
              </Select>
            }
          />
        </Group>
        <Footnotes
          items={
            limits.ipMode !== "full" || limits.queryStrings !== "keep" ? [{ icon: InfoIcon, text: MORE }] : []
          }
        />
      </Section>

      <Section label="Request logs" icon={ListBulletsIcon}>
        <Group>
          <Row
            icon={HardDrivesIcon}
            title="Size"
            subtitle="Kept on your servers, per cluster."
            right={
              <Select
                aria-label="Request log size"
                className="w-32"
                value={String(logs.maxMb)}
                disabled={!admin}
                onChange={(e) => {
                  const mb = Number(e.target.value);
                  void save({ requestLogMaxMb: mb, requestLogMaxDays: logs.maxDays }, `Request logs: up to ${sizeLabel(mb)}`);
                }}
              >
                {[...new Set([...SIZES, logs.maxMb])]
                  .sort((a, b) => a - b)
                  .map((mb) => (
                    <option key={mb} value={mb}>
                      {sizeLabel(mb)}
                    </option>
                  ))}
              </Select>
            }
          />
          <Row
            icon={CalendarBlankIcon}
            title="Days"
            subtitle="The oldest go first."
            right={
              <Select
                aria-label="Request log days"
                className="w-32"
                value={String(logs.maxDays)}
                disabled={!admin}
                onChange={(e) => {
                  const d = Number(e.target.value);
                  void save(
                    { requestLogMaxMb: logs.maxMb, requestLogMaxDays: d },
                    `Request logs: ${d === 1 ? "1 day" : `${d} days`}`,
                  );
                }}
              >
                {[...new Set([...REQUEST_LOG_DAYS, logs.maxDays])]
                  .sort((a, b) => a - b)
                  .map((d) => (
                    <option key={d} value={d}>
                      {d === 1 ? "1 day" : `${d} days`}
                    </option>
                  ))}
              </Select>
            }
          />
        </Group>
      </Section>

      {installation ? (
        <Section label="Analytics" icon={ChartLineUpIcon}>
          <Group>
            <Row
              icon={ClockIcon}
              title="Kept for"
              subtitle={`Up to ${installation} months. Older analytics go each night.`}
              right={
                <Select
                  aria-label="Analytics kept for"
                  className="w-32"
                  value={String(months)}
                  disabled={!admin}
                  onChange={(e) => {
                    const m = Number(e.target.value);
                    void save({ analyticsMonths: m === installation ? null : m }, `Analytics: ${m} months`);
                  }}
                >
                  {[...ANALYTICS_MONTHS.filter((m) => m < installation), installation].map((m) => (
                    <option key={m} value={m}>
                      {m} months
                    </option>
                  ))}
                </Select>
              }
            />
          </Group>
        </Section>
      ) : null}
    </>
  );
}
