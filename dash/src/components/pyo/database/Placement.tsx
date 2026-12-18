import {
  ArrowRightIcon,
  CheckCircleIcon,
  CopySimpleIcon,
  CrownSimpleIcon,
  HardDrivesIcon,
  StackIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useState } from "react";
import { instanceMemoryRequest, memText, SIZE_SPECS } from "~/components/pyo/Databases";
import { RoomNote } from "~/components/pyo/RoomNote";
import { Badge, Status, type Tone } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { Dialog } from "~/components/ui/Dialog";
import { GeneralFields } from "~/components/pyo/wizard/steps";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { Callout, Progress } from "~/components/ui/Panel";
import { plural, timeAgo } from "~/lib/pyo/format";
import { draftServerTags, type DeployDraft } from "~/lib/pyo/draft";
import {
  anywhere,
  isAny,
  matching,
  onMatching,
  planMoves,
  runsDatabases,
  samePlacement,
  type PlannedMove,
  type Rule,
} from "~/lib/pyo/placement";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Cluster, ClusterServer, Database } from "~/lib/pyo/types";

// Where a database's instances run, picked the way a service's is in the
// deploy form: a region of its cluster (or anywhere in it), every server
// with a tag, or servers picked by name. Stored as a service's placement
// (servers and tags) and location. New instances and read replicas follow
// it; instances already running move only when asked, one at a time.

/** What the picker edits: the deploy form's fields for where a service runs. */
export type Where = Pick<DeployDraft, "clusterId" | "placement" | "location" | "serverTags" | "serverNames">;

const WHERE_KEYS = ["clusterId", "placement", "location", "serverTags", "serverNames"] as const;

/** Anywhere in a cluster. */
export const anywhereIn = (clusterId: string): Where => ({
  clusterId,
  placement: "location",
  location: "",
  serverTags: [],
  serverNames: [],
});

/** A database's rule, as the picker shows it. */
export const whereOf = (d: Pick<Database, "clusterId" | "placement" | "location">): Where => ({
  clusterId: d.clusterId,
  placement: d.placement?.tags?.length ? "tags" : d.placement?.servers?.length ? "servers" : "location",
  location: d.location ?? "",
  serverTags: d.placement?.tags ?? [],
  serverNames: d.placement?.servers ?? [],
});

/** The rule the picker stands for. A tag of the cluster itself is all of its servers. */
export const ruleOf = (w: Where, s: { clusters: Pick<Cluster, "id" | "tags">[] }): Rule => ({
  location: w.placement === "location" ? w.location || null : null,
  servers: w.placement === "servers" ? w.serverNames : [],
  tags: w.placement === "tags" ? draftServerTags(s, w) : [],
});

/** A database's rule; absent is anywhere in its cluster. */
export const ruleOfDatabase = (d: Pick<Database, "placement" | "location">): Rule => ({
  servers: d.placement?.servers ?? [],
  tags: d.placement?.tags ?? [],
  location: d.location ?? null,
});

/** The fields createDatabase and updateDatabase take for a rule. */
export const ruleFields = (r: Rule) => ({
  placement: isAny(r) ? null : { servers: r.servers, tags: r.tags },
  location: r.location ?? null,
});

const sameRule = (a: Rule, b: Rule) => samePlacement(a, b) && (a.location ?? null) === (b.location ?? null);

/** What's wrong with the choice itself ("" when fine). */
export const whereError = (w: Where) =>
  w.placement === "tags" && !w.serverTags.length
    ? "Pick a tag."
    : w.placement === "servers" && !w.serverNames.length
      ? "Pick at least one server."
      : "";

/** The cluster's servers, leaving ones aside. */
export const clusterServers = (servers: ClusterServer[], clusterId: string) =>
  servers.filter((n) => n.clusterId === clusterId && !n.removal);

/** Nothing to choose: one cluster, with one server and no tags. */
export function nothingToChoose(clusters: Cluster[], servers: ClusterServer[]) {
  if (clusters.length !== 1) return false;
  const own = clusterServers(servers, clusters[0].id);
  return own.length < 2 && !own.some((n) => n.tags?.length) && !clusters[0].tags?.length;
}

/**
 * The deploy form's picker: Region, Tags or Servers. `only`: the cluster
 * it's on, for a database that already runs there; without it, picking a
 * region of another cluster picks that cluster too.
 */
export function WherePicker({
  value,
  onChange,
  only,
  legend,
}: {
  value: Where;
  onChange: (w: Where) => void;
  only?: string;
  legend?: boolean;
}) {
  // The picker reads only these of a deploy's draft (no GPUs, no volumes to carry).
  const d = { ...value, resources: { gpu: 0 }, volumes: [] } as unknown as DeployDraft;
  return (
    <GeneralFields
      d={d}
      set={(patch) => {
        const next = { ...value };
        for (const k of WHERE_KEYS) if (k in patch) Object.assign(next, { [k]: patch[k] });
        onChange(next);
      }}
      errors={{}}
      part="placement"
      only={only}
      legend={legend}
    />
  );
}

/** "No server in Frankfurt, DE", "No server tagged db", "None of the picked servers", "No server". */
function none(p: Rule) {
  if (anywhere(p)) return "No server";
  if (isAny(p)) return `No server in ${p.location}`;
  if (p.tags.length === 1 && !p.servers.length) return `No server tagged ${p.tags[0]}`;
  return "None of the picked servers";
}

const WORDS = ["no", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine"];

/**
 * One plain warning for running `instances` of this size under a rule, or
 * null: no server matches, none has room, or fewer servers match than it
 * has instances (so some would share one). `own`: memory (MiB) its running
 * instances hold on each server, given back when they're resized.
 */
export function placementNote({
  p,
  servers,
  clusterId,
  instances,
  engine,
  size,
  mem,
  own = {},
}: {
  p: Rule;
  servers: ClusterServer[];
  clusterId: string;
  instances: number;
  engine: Database["engine"];
  size: string;
  /** Custom's memory (MiB). */
  mem: number;
  own?: Record<string, number>;
}): string | null {
  const picked = matching(p, servers, clusterId);
  if (!picked.length) return anywhere(p) ? null : p.servers.length ? "Pick at least one server." : `${none(p)} is in this cluster.`;
  const ok = picked.filter(runsDatabases);
  if (!ok.length) return `${none(p)} can run databases right now.`;
  // Room, when every one of them has said what it has.
  const need = instanceMemoryRequest(engine, size, size === "custom" ? mem : (SIZE_SPECS[size]?.mem ?? mem));
  const known = ok.every((n) => n.allocatable && n.allocatable.cpu > 0);
  const free = (n: ClusterServer) =>
    Math.floor(((n.allocatable?.memoryGi ?? 0) - (n.requested?.memoryGi ?? 0)) * 1024) + (own[n.name] ?? 0);
  const roomy = known ? ok.filter((n) => free(n) >= need) : ok;
  if (!roomy.length) {
    const most = Math.max(0, ...ok.map(free));
    return `${none(p)} has room for this size. Each instance needs ${memText(need)} of memory and the most free on one is ${memText(most)}.`;
  }
  if (instances <= roomy.length) return null;
  const n = roomy.length;
  const which =
    n < ok.length
      ? `only ${WORDS[n] ?? n} matching ${n === 1 ? "server has" : "servers have"} room`
      : anywhere(p)
        ? `the cluster has only ${WORDS[n] ?? n} ${n === 1 ? "server" : "servers"}`
        : `only ${WORDS[n] ?? n} ${n === 1 ? "server matches" : "servers match"}`;
  const share =
    n === 1 ? "they would all run on one server" : instances - n === 1 ? "two instances would share a server" : "some servers would run more than one instance";
  return `${instances} instances but ${which}; ${share}.`;
}

type Instance = { name: string; role: "primary" | "replica" | "read"; server: string; ready: boolean };

/** Its instances, primary first, then replicas and read replicas. */
export function instancesOfDatabase(d: Database): Instance[] {
  return [
    ...(d.members ?? []).map((m) => ({ name: m.name, role: m.role, server: m.server, ready: m.ready })),
    ...(d.readReplicas?.members ?? []).map((m) => ({ name: m.name, role: "read" as const, server: m.server, ready: m.ready })),
  ];
}

const ROLE: Record<Instance["role"], string> = { primary: "Primary", replica: "Replica", read: "Read replica" };
const ROLE_ICON = { primary: CrownSimpleIcon, replica: StackIcon, read: CopySimpleIcon };

/** The moves, one per line: "shop-db-2 · Replica   sgp-1 → nyc-2". */
function MoveList({ moves }: { moves: PlannedMove[] }) {
  return (
    <ol className="overflow-hidden rounded-xl border border-frame-border bg-muted [&>*+*]:border-t [&>*+*]:border-divider">
      {moves.map((m, i) => (
        <li key={m.member} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2 text-[13px]">
          <span className="w-4 text-right text-[12px] tabular-nums text-muted-foreground">{i + 1}</span>
          <span className="min-w-0 flex-1">
            <span className="font-medium">{m.member}</span> <Badge>{ROLE[m.role]}</Badge>
          </span>
          <span className="inline-flex items-center gap-1.5 font-mono text-[12px]">
            {m.from}
            <ArrowRightIcon size={12} className="text-muted-foreground" />
            {m.to}
          </span>
        </li>
      ))}
    </ol>
  );
}

/**
 * Asks before instances move: which moves, in order, and what each does to
 * connections. While saving a new rule, it can also be saved without moving.
 */
function MoveDialog({
  open,
  d,
  moves,
  saving,
  note,
  onClose,
  onSaveOnly,
  onMove,
}: {
  open: boolean;
  d: Database;
  moves: PlannedMove[];
  /** A new rule is being saved with it. */
  saving: boolean;
  note: string | null;
  onClose: () => void;
  onSaveOnly: () => void;
  onMove: () => void;
}) {
  const primary = moves.some((m) => m.role === "primary");
  const single = d.instances < 2;
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title={`Move ${plural(moves.length, "instance")} of ${d.name}?`}
      description="One at a time. Each instance copies its data to the new server and starts there before the next one moves."
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          {saving ? (
            <Button variant="secondary" size="sm" onClick={onSaveOnly}>
              Save, move later
            </Button>
          ) : null}
          <Button size="sm" onClick={onMove}>
            {saving ? "Save and move" : `Move ${plural(moves.length, "instance")}`}
          </Button>
        </>
      }
    >
      <div className="space-y-3">
        <MoveList moves={moves} />
        <ul className="space-y-1.5 text-[12.5px] text-muted-foreground">
          {primary && single ? (
            <li className="flex gap-2">
              <WarningIcon size={14} className="mt-0.5 shrink-0 text-warning" />
              It has one instance, so it's unavailable while its data is copied.
            </li>
          ) : primary ? (
            <li className="flex gap-2">
              <CrownSimpleIcon size={14} className="mt-0.5 shrink-0" />
              The primary moves last. A replica takes over first, so connections drop for a few seconds.
            </li>
          ) : (
            <li className="flex gap-2">
              <CheckCircleIcon size={14} className="mt-0.5 shrink-0" />
              Only replicas move. The primary keeps serving.
            </li>
          )}
          {note ? (
            <li className="flex gap-2">
              <WarningIcon size={14} className="mt-0.5 shrink-0 text-warning" />
              {note}
            </li>
          ) : null}
        </ul>
      </div>
    </Dialog>
  );
}

/** A running move: how far it got, step by step; or how the last one ended. */
function MoveProgress({ d }: { d: Database }) {
  const m = d.move;
  if (!m) return null;
  const done = m.steps.filter((s) => s.state === "done").length;
  if (m.state === "done")
    return (
      <Footnotes
        items={[{ icon: CheckCircleIcon, text: `Moved ${plural(m.steps.length, "instance")} ${timeAgo(m.finishedAt ?? m.startedAt)}.` }]}
      />
    );
  const current = m.steps.find((s) => s.state === "moving" || s.state === "failed");
  return (
    <Group>
      <Row
        icon={HardDrivesIcon}
        title={m.state === "failed" ? "Move stopped" : "Moving instances"}
        subtitle={
          m.state === "failed" ? (
            <span className="text-destructive">{m.message || `${current?.member ?? "An instance"} couldn't move.`}</span>
          ) : current ? (
            `${done} of ${m.steps.length} moved. Now ${current.member}, ${current.from} to ${current.to}.`
          ) : (
            `${done} of ${m.steps.length} moved.`
          )
        }
        right={
          m.state === "failed" ? (
            <Button size="sm" variant="secondary" onClick={() => void move(d)}>
              Try again
            </Button>
          ) : null
        }
      >
        <Progress percent={Math.round((done / Math.max(1, m.steps.length)) * 100)} label="Instances moved" />
      </Row>
    </Group>
  );
}

async function move(d: Database) {
  const r = await api.moveDatabase(d.id);
  if ("error" in r) toast({ tone: "error", title: "Not moved", description: r.error });
  else toast({ title: `Moving ${d.name}`, description: "One instance at a time. Progress shows here." });
}

/**
 * A database's Settings section: the rule, what it matches, and where each
 * instance runs, marked when its server no longer matches. Changing the
 * rule asks whether to move what's outside it now.
 */
export function PlacementSection({ d }: { d: Database }) {
  const s = usePyo();
  const saved = ruleOfDatabase(d);
  const [choice, setChoice] = useState<Where>(() => whereOf(d));
  const [asking, setAsking] = useState<"save" | "move" | null>(null);
  const p = ruleOf(choice, s);
  const dirty = !sameRule(p, saved) || choice.placement !== whereOf(d).placement;
  const error = whereError(choice);
  const instances = instancesOfDatabase(d);
  const moving = d.move?.state === "moving";
  const stepOf = (name: string) => (moving ? d.move?.steps.find((x) => x.member === name) : undefined);
  // Against the rule saved; while editing, the moves the new rule would need.
  const rule = dirty ? p : saved;
  const plan = planMoves(instances, rule, s.servers, d.clusterId);
  const outside = instances.filter((i) => !onMatching(saved, s.servers, d.clusterId, i.server));
  const savedPlan = planMoves(instances, saved, s.servers, d.clusterId);
  const note = placementNote({
    p: rule,
    servers: s.servers,
    clusterId: d.clusterId,
    instances: d.instances,
    engine: d.engine,
    size: d.size,
    mem: d.memoryMi ?? 0,
    own: memoryOnServers(d),
  });

  const save = async (andMove: boolean) => {
    setAsking(null);
    const r = await api.updateDatabase(d.id, ruleFields(p));
    if ("error" in r) return toast({ tone: "error", title: "Not saved", description: r.error });
    if (andMove) await move(d);
    else
      toast({
        title: "Saved",
        description: plan.length ? "New instances follow it. The others stay until you move them." : "New instances follow it.",
      });
  };

  const tone = (i: Instance): [Tone, string] => {
    const step = stepOf(i.name);
    if (step?.state === "moving") return ["progress", `Moving to ${step.to}`];
    if (step?.state === "waiting") return ["neutral", "Waiting to move"];
    if (!onMatching(saved, s.servers, d.clusterId, i.server)) return ["warning", "Doesn't match"];
    return ["success", "Matches"];
  };

  return (
    <Section label="Where it runs" icon={HardDrivesIcon}>
      {moving || d.move?.state === "failed" ? <MoveProgress d={d} /> : null}
      <div className="space-y-2">
        <WherePicker value={choice} onChange={setChoice} only={d.clusterId} />
        {error && choice.placement === "servers" ? <p className="px-1 text-[12px] text-destructive">{error}</p> : null}
      </div>
      {dirty ? (
        <SaveBar
          disabled={!!error || moving}
          onDiscard={() => setChoice(whereOf(d))}
          onSave={() => (plan.length ? setAsking("save") : void save(false))}
        />
      ) : null}
      <RoomNote text={note} />
      <Group>
        {instances.map((i) => {
          const [t, label] = tone(i);
          return (
            <Row
              key={i.name}
              icon={ROLE_ICON[i.role]}
              title={
                <span className="inline-flex items-center gap-2">
                  {i.name}
                  <Badge>{ROLE[i.role]}</Badge>
                </span>
              }
              subtitle={i.server ? `On ${i.server}` : "Not placed yet"}
              right={<Status tone={t} label={label} className="text-[12.5px]" />}
            />
          );
        })}
        {!instances.length ? <Row icon={StackIcon} title="No instances reported yet" /> : null}
      </Group>
      {outside.length && !moving && !dirty ? (
        <Callout tone="warning" icon={WarningIcon}>
          <span className="flex flex-wrap items-center justify-between gap-2">
            <span>
              {outside.length === 1
                ? `${outside[0].name} runs on ${outside[0].server}, which no longer matches.`
                : `${plural(outside.length, "instance")} run on servers that no longer match.`}
            </span>
            {savedPlan.length ? (
              <Button size="xs" variant="secondary" onClick={() => setAsking("move")}>
                Move {plural(savedPlan.length, "instance")}
              </Button>
            ) : null}
          </span>
        </Callout>
      ) : null}
      {!moving && d.move?.state === "done" ? <MoveProgress d={d} /> : null}
      <Footnotes
        items={[
          { icon: StackIcon, text: "New instances and read replicas follow the rule." },
          { icon: HardDrivesIcon, text: "Running instances stay put when tags change. Move them when it suits you." },
        ]}
      />
      <MoveDialog
        open={asking !== null}
        d={d}
        moves={asking === "save" ? plan : savedPlan}
        saving={asking === "save"}
        note={note}
        onClose={() => setAsking(null)}
        onSaveOnly={() => void save(false)}
        onMove={() => (asking === "save" ? void save(true) : (setAsking(null), void move(d)))}
      />
    </Section>
  );
}

/** Its total memory on each server it runs on (MiB), for the room checks of a resize. */
export function memoryOnServers(d: Database) {
  const own: Record<string, number> = {};
  const each = instanceMemoryRequest(d.engine, d.size, d.memoryMi ?? SIZE_SPECS[d.size]?.mem ?? 0);
  for (const i of instancesOfDatabase(d)) own[i.server] = (own[i.server] ?? 0) + each;
  return own;
}
