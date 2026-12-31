import { PlugsConnectedIcon, StackIcon } from "@phosphor-icons/react";
import { useState, type ReactNode } from "react";
import { TimeSeriesChart } from "~/components/charts/Charts";
import { Card } from "~/components/pyo/AnalyticsCard";
import { bytes } from "~/components/pyo/ConnectionsCard";
import { TimeAgo } from "~/components/pyo/common";
import { Badge, type Tone } from "~/components/ui/Badge";
import { FilterChip } from "~/components/ui/FilterChip";
import { Flag } from "~/components/ui/Flag";
import { Group, Section } from "~/components/ui/Grouped";
import { EmptyState, ErrorState, Skeleton } from "~/components/ui/Panel";
import { StatTab } from "~/components/ui/Stat";
import { Table, Td, Th, Tr } from "~/components/ui/Table";
import { fetchConnections, type ConnectionsResponse } from "~/lib/pyo/backend";
import { compact, duration, plural } from "~/lib/pyo/format";
import { gatewayPorts, portLabel } from "~/lib/pyo/gatewayPorts";
import { countryName } from "~/lib/pyo/location";
import { useQuery } from "~/lib/pyo/query";
import type { Application } from "~/lib/pyo/types";

// Connections to one service's public TCP and UDP ports, as the gateway
// counts them: all its ports, or one.

const OUTCOME: Record<string, { label: string; tone: Tone }> = {
  ok: { label: "OK", tone: "success" },
  blocked: { label: "Blocked", tone: "danger" },
  limited: { label: "Over the limit", tone: "warning" },
  unreachable: { label: "Unreachable", tone: "warning" },
};
const country = (code: string) => (code && code !== "??" ? countryName(code) : "Unknown");
const took = (ms: number) => (ms < 1000 ? `${Math.round(ms)} ms` : duration(ms));

export function PortAnalytics({
  services,
  app,
  port,
  range,
  onFilter,
  bar,
}: {
  /** The services to pick from. */
  services: { value: string; label: string }[];
  app: Application;
  /** "5353/UDP", or undefined for all of them. */
  port?: string;
  range: string;
  onFilter: (next: { service?: string; port?: string }) => void;
  /** The page's filter bar around these controls. */
  bar: (controls: ReactNode) => ReactNode;
}) {
  const [metric, setMetric] = useState(0);
  const q = useQuery(
    `ports:${app.id}:${port ?? "all"}:${range}`,
    () => fetchConnections(app.id, range, port),
    { refreshMs: 30_000 },
  );
  // Its ports now, and ones it had in this range.
  const ports = [
    ...new Set([
      ...gatewayPorts(app).map((p) => portLabel(p.publicPort ?? p.containerPort, p.protocol)),
      ...(q.data?.ports ?? []).map((p) => portLabel(p.port, p.protocol)),
      ...(port ? [port] : []),
    ]),
  ].sort((a, b) => parseInt(a) - parseInt(b) || a.localeCompare(b));

  return (
    <>
      {bar(
        <>
          <FilterChip
            icon={StackIcon}
            menuLabel="Service"
            items={services}
            active={app.id !== services[0].value}
            value={app.id}
            onChange={(v) => onFilter({ service: v, port: undefined })}
          />
          <FilterChip
            icon={PlugsConnectedIcon}
            menuLabel="Port"
            items={[{ value: "all", label: "All ports" }, ...ports.map((p) => ({ value: p, label: p }))]}
            active={!!port}
            value={port ?? "all"}
            onChange={(v) => onFilter({ port: v === "all" ? undefined : v })}
          />
        </>,
      )}
      {q.status === "loading" ? (
        <div className="space-y-7" aria-busy aria-label="Loading connections">
          <Skeleton className="h-[380px] rounded-xl" />
          <Skeleton className="h-40 rounded-xl" />
          <div className="grid gap-2 md:grid-cols-2">
            <Skeleton className="h-60 rounded-xl" />
            <Skeleton className="h-60 rounded-xl" />
          </div>
        </div>
      ) : q.status === "error" ? (
        <Group>
          <ErrorState title="Couldn't load connections" description={q.error} onRetry={q.retry} />
        </Group>
      ) : (
        <Loaded data={q.data} port={port} range={range} metric={metric} onMetric={setMetric} onRetry={q.retry} />
      )}
    </>
  );
}

function Loaded({
  data,
  port,
  range,
  metric,
  onMetric,
  onRetry,
}: {
  data: ConnectionsResponse;
  port?: string;
  range: string;
  metric: number;
  onMetric: (i: number) => void;
  onRetry: () => void;
}) {
  // The API lists every port, whichever one is picked.
  const ports = data.ports
    .filter((p) => !port || portLabel(p.port, p.protocol) === port)
    .sort((a, b) => b.connections - a.connections);
  if (!ports.length && !data.recent.length)
    return (
      <Group>
        <EmptyState
          icon={PlugsConnectedIcon}
          title="No connections in this range yet"
          description={data.recentError ?? "Counted when a connection closes."}
        />
      </Group>
    );
  const has = (protocol: string) =>
    port ? port.endsWith(protocol) : [...ports, ...data.recent].some((p) => p.protocol === protocol);
  // A UDP exchange's time includes the minute it was quiet, so it isn't shown.
  const [tcp, udp] = [has("TCP"), has("UDP")];
  const sum = (pick: (p: (typeof ports)[number]) => number) => ports.reduce((n, p) => n + pick(p), 0);
  const metrics = [
    {
      name: "Connections",
      label: "Connections",
      value: compact(sum((p) => p.connections)),
      values: data.series.map((p) => p.connections),
      format: compact,
    },
    {
      name: "Clients",
      label: <span title="A client that uses two ports counts on each.">Clients</span>,
      value: compact(sum((p) => p.clients)),
      values: data.series.map((p) => p.clients),
      format: compact,
    },
    {
      name: "Data",
      label: "Data",
      value: bytes(sum((p) => p.bytesIn + p.bytesOut)),
      values: data.series.map((p) => p.bytes),
      format: bytes,
    },
  ];
  const m = metrics[metric];
  const addresses = !!data.ipMode && data.ipMode !== "none";
  const num = "whitespace-nowrap text-right tabular-nums";

  return (
    <>
      <div className="space-y-2">
        <section aria-label="Connections" className="overflow-hidden rounded-xl border border-frame-border bg-muted">
          <div role="tablist" aria-label="Metric" className="grid grid-cols-3 border-b border-divider">
            {metrics.map((x, i) => (
              <StatTab
                key={x.name}
                selected={i === metric}
                onSelect={() => onMetric(i)}
                className="border-r border-divider last:border-r-0"
                label={x.label}
                value={x.value}
              />
            ))}
          </div>
          <div className="px-3 pb-3 pt-5 sm:px-5">
            <TimeSeriesChart
              label={`${m.name} over the last ${range}`}
              area
              times={data.series.map((p) => p.at)}
              series={[{ key: m.name, label: m.name, color: "var(--series-1)", values: m.values }]}
              format={m.format}
              height={240}
            />
          </div>
        </section>
        <p className="px-1 text-[12px] text-muted-foreground">
          {udp
            ? "On UDP, a connection is one exchange, not a packet. It counts after a minute without packets."
            : "Counted when a connection closes."}
        </p>
      </div>

      {ports.length ? (
        <Section label="Ports">
          <Group>
            <Table>
              <thead>
                <tr>
                  <Th>Port</Th>
                  <Th className="text-right">Connections</Th>
                  <Th className="text-right">Clients</Th>
                  <Th className="text-right">In</Th>
                  <Th className="text-right">Out</Th>
                  {tcp ? (
                    <>
                      <Th className="text-right">Median duration</Th>
                      <Th className="text-right">p95 duration</Th>
                    </>
                  ) : null}
                </tr>
              </thead>
              <tbody>
                {ports.map((p) => (
                  <Tr key={portLabel(p.port, p.protocol)}>
                    <Td>
                      <PortName port={p.port} protocol={p.protocol} />
                    </Td>
                    <Td className={num}>{compact(p.connections)}</Td>
                    <Td className={num}>{compact(p.clients)}</Td>
                    <Td className={num}>{bytes(p.bytesIn)}</Td>
                    <Td className={num}>{bytes(p.bytesOut)}</Td>
                    {tcp ? (
                      <>
                        <Td className={num}>{p.protocol === "UDP" ? "–" : took(p.durationP50Ms)}</Td>
                        <Td className={num}>{p.protocol === "UDP" ? "–" : took(p.durationP95Ms)}</Td>
                      </>
                    ) : null}
                  </Tr>
                ))}
              </tbody>
            </Table>
          </Group>
        </Section>
      ) : null}

      <div className="grid gap-2 md:grid-cols-2">
        <Card
          title="Outcomes"
          summary={udp ? "Blocked UDP traffic isn't logged" : "How connections ended"}
          column="Connections"
          rows={data.outcomes.map((o) => ({
            key: o.outcome,
            label: OUTCOME[o.outcome]?.label ?? o.outcome,
            value: o.count,
          }))}
        />
        <Card
          title="Countries"
          summary={`Connections from ${plural(data.countries.length, "country", "countries")}`}
          column="Connections"
          rows={data.countries.map((c) => ({
            key: c.code,
            label: (
              <span className="flex items-center gap-2">
                <Flag country={c.code === "??" ? "" : c.code} size={14} />
                {country(c.code)}
              </span>
            ),
            text: country(c.code),
            value: c.connections,
          }))}
        />
      </div>

      <Section label="Latest connections">
        <Group>
          {data.recentError ? (
            <ErrorState title="Couldn't load the latest connections" description={data.recentError} onRetry={onRetry} />
          ) : data.recent.length ? (
            <Table>
              <thead>
                <tr>
                  <Th>Time</Th>
                  <Th>Port</Th>
                  {addresses ? <Th>Address</Th> : null}
                  <Th>Country</Th>
                  {tcp ? <Th className="text-right">Duration</Th> : null}
                  <Th className="text-right">In</Th>
                  <Th className="text-right">Out</Th>
                  <Th>Outcome</Th>
                </tr>
              </thead>
              <tbody>
                {data.recent.map((r, i) => (
                  <Tr key={`${r.at}-${i}`}>
                    <Td className="text-muted-foreground">
                      <TimeAgo at={r.at} />
                    </Td>
                    <Td>
                      <PortName port={r.port} protocol={r.protocol} />
                    </Td>
                    {addresses ? <Td className="whitespace-nowrap font-mono">{r.ip || "–"}</Td> : null}
                    <Td>
                      <span className="inline-flex items-center gap-1.5 whitespace-nowrap">
                        <Flag country={r.country === "??" ? "" : r.country} size={14} />
                        {country(r.country)}
                      </span>
                    </Td>
                    {tcp ? <Td className={num}>{r.protocol === "UDP" ? "–" : took(r.durationMs)}</Td> : null}
                    <Td className={num}>{bytes(r.bytesIn)}</Td>
                    <Td className={num}>{bytes(r.bytesOut)}</Td>
                    <Td>
                      <Badge tone={OUTCOME[r.outcome]?.tone}>{OUTCOME[r.outcome]?.label ?? r.outcome}</Badge>
                    </Td>
                  </Tr>
                ))}
              </tbody>
            </Table>
          ) : (
            <p className="px-4 py-6 text-center text-[12.5px] text-muted-foreground">No recent connections kept</p>
          )}
        </Group>
      </Section>
    </>
  );
}

function PortName({ port, protocol }: { port: number; protocol: string }) {
  return (
    <span className="font-mono tabular-nums">
      {port}
      <span className="text-muted-foreground">/{protocol}</span>
    </span>
  );
}
