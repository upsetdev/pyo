import { CircleNotchIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Badge } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog, Dialog } from "~/components/ui/Dialog";
import { Field, Input, Segmented } from "~/components/ui/Field";
import { Panel } from "~/components/ui/Panel";
import { StatusNote } from "~/components/ui/StatusNote";
import { fetchSplit, type SplitVersion } from "~/lib/pyo/backend";
import { compact, cpu, mem, pct, shortSha, timeAgo } from "~/lib/pyo/format";
import { useQuery } from "~/lib/pyo/query";
import {
  activeDeploymentFor,
  api,
  desiredReplicas,
  usePyo,
  type PyoState,
} from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Application, Deployment, TrafficSplit } from "~/lib/pyo/types";

// A traffic split: a new version runs next to a service's current one and a
// share of its visitors get it. The new version is a copy of the service
// (previewOf), whose id and share the service carries in `split`.

const SHARES = [5, 10, 25, 50, 75];

/** Why a service's traffic can't be split, in a few words for the menu. */
export function splitBlocked(s: PyoState, app: Application): string | undefined {
  if (!app.currentDeploymentId) return "Deploy it first";
  if (!app.domains.some((d) => app.ports.some((p) => p.name === d.portName)))
    return "Needs a domain";
  if (s.volumes.some((v) => v.serviceId === app.id)) return "Has a volume";
  if (app.source.type === "upload") return "Not for folder uploads";
}

function SharePicker({
  value,
  onChange,
  shares = SHARES,
}: {
  value: number;
  onChange: (v: number) => void;
  shares?: number[];
}) {
  // A share set through the API can be any number.
  const all = shares.includes(value) ? shares : [...shares, value].sort((a, b) => a - b);
  return (
    <Segmented
      label="Visitors who get the new version"
      value={String(value)}
      onChange={(v) => onChange(Number(v))}
      options={all.map((n) => ({ value: String(n), label: `${n}%` }))}
    />
  );
}

export function SplitDialog({
  app,
  open,
  onClose,
  onStarted,
}: {
  app: Application;
  open: boolean;
  onClose: () => void;
  onStarted: () => void;
}) {
  const git = app.source.type === "git" ? app.source : null;
  const image = app.source.type === "image" ? app.source : null;
  const [version, setVersion] = useState("");
  const [percent, setPercent] = useState(10);
  const [busy, setBusy] = useState(false);
  const v = version.trim();
  const badCommit = !!git && !!v && !/^[0-9a-f]{40}$/.test(v);
  const replicas = Math.max(1, desiredReplicas(app));
  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="Split traffic"
      description="Give a new version to some visitors. Everyone else stays on the current one."
      onSubmit={async () => {
        if (busy || badCommit) return;
        setBusy(true);
        const res = await api.startSplit(
          app.id,
          percent,
          v ? (git ? { commit: v } : { reference: v }) : {},
        );
        setBusy(false);
        if (!res) return;
        if (res.warning)
          toast({ tone: "warning", title: "Starting the new version", description: res.warning });
        onClose();
        onStarted();
      }}
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" size="sm" disabled={busy || badCommit}>
            {busy ? "Starting…" : "Start split"}
          </Button>
        </>
      }
    >
      <div className="space-y-5">
        {git || image ? (
          <Field
            label={git ? "Commit" : "Tag or digest"}
            hint={
              git
                ? `Empty: the latest on ${git.branch}.`
                : `Empty: ${image?.reference || "latest"}, pulled again.`
            }
            error={badCommit ? "Paste the whole commit, 40 characters." : undefined}
          >
            {(p) => (
              <Input
                {...p}
                value={version}
                onChange={(e) => setVersion(e.target.value)}
                placeholder={git ? `Latest on ${git.branch}` : image?.reference || "latest"}
                className="font-mono"
                spellCheck={false}
                autoComplete="off"
              />
            )}
          </Field>
        ) : null}
        <div className="space-y-2">
          <p className="text-[13px] font-medium">Visitors who get it</p>
          <SharePicker value={percent} onChange={setPercent} shares={SHARES.slice(0, 4)} />
        </div>
        <ul className="list-disc space-y-1.5 pl-4 text-[12.5px] text-muted-foreground">
          {app.runtime.static ? null : (
            <li>
              Runs {replicas} more {replicas === 1 ? "replica" : "replicas"} until the split ends:
              up to {cpu(app.resources.cpuLimit * replicas)} and{" "}
              {mem(app.resources.memoryLimit * replicas)}.
            </li>
          )}
          <li>
            Visitors stay on one version by IP address. People on the same network get the same
            version.
          </li>
          <li>
            Both versions use the same variables and databases. A migration in the new version
            affects everyone.
          </li>
        </ul>
      </div>
    </Dialog>
  );
}

const nameOf = (d: Deployment | undefined) =>
  d ? d.revisionLabel || (d.revision ? shortSha(d.revision) : d.id) : "the new version";

function Version({
  d,
  isNew,
  percent,
  numbers,
  bad,
}: {
  d: Deployment | undefined;
  isNew: boolean;
  percent: number;
  numbers: SplitVersion | undefined;
  bad: boolean;
}) {
  const facts: [string, string, boolean][] = [
    ["Requests", numbers?.requests == null ? "–" : compact(numbers.requests), false],
    ["Errors", numbers?.errorRate == null ? "–" : pct(numbers.errorRate, 1), bad],
    ["p95", numbers?.p95 == null ? "–" : `${Math.round(numbers.p95)} ms`, false],
  ];
  return (
    <div className="min-w-0 space-y-2 px-4 py-3.5">
      <h3 className="flex min-w-0 items-center gap-2 text-[13px] font-medium">
        <span aria-hidden className={`h-2.5 w-2.5 shrink-0 rounded-sm ${isNew ? "bg-info" : "bg-foreground/30"}`} />
        <span className="truncate font-mono text-[12.5px]">{d ? nameOf(d) : "–"}</span>
        <Badge tone={isNew ? "info" : "neutral"}>{isNew ? "New" : "Current"}</Badge>
      </h3>
      <p className="text-[20px] font-semibold leading-7 tabular-nums tracking-tight">
        {percent}%{" "}
        <span className="text-[12px] font-normal tracking-normal text-muted-foreground">
          of visitors
        </span>
      </p>
      <dl className="grid grid-cols-3 gap-x-3">
        {facts.map(([label, value, danger]) => (
          <div key={label} className="min-w-0">
            <dt className="text-[12px] text-muted-foreground">{label}</dt>
            <dd className={`truncate text-[13px] tabular-nums ${danger ? "text-destructive" : ""}`}>
              {value}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** A running split: both versions, their share and numbers, and how it ends. */
export function SplitCard({ app, split }: { app: Application; split: TrafficSplit }) {
  const s = usePyo();
  const [picked, setPicked] = useState<number | null>(null);
  const [asking, setAsking] = useState<"stop" | "finish" | null>(null);
  const [busy, setBusy] = useState(false);
  const q = useQuery(`split:${app.id}:${split.newServiceId}`, () => fetchSplit(app.id), {
    refreshMs: 15_000,
  });
  const numbers = q.status === "success" ? q.data.split : null;
  const copy = s.services.find((a) => a.id === split.newServiceId);
  const live = s.deployments.find((d) => d.id === app.currentDeploymentId);
  const rolling = activeDeploymentFor(s, split.newServiceId);
  const next =
    s.deployments.find((d) => d.id === copy?.currentDeploymentId) ??
    rolling ??
    s.deployments
      .filter((d) => d.serviceId === split.newServiceId)
      .sort((a, b) => b.createdAt - a.createdAt)[0];
  const running = split.state === "running";
  const starting = split.state === "starting";
  const share = picked ?? split.percent;
  const now = starting ? 0 : split.percent;
  const worse = running && !!numbers?.worse;
  const run = async (what: () => Promise<unknown>) => {
    setBusy(true);
    await what();
    setBusy(false);
  };
  const stop = (
    <Button
      size="sm"
      variant="secondary"
      disabled={busy || !(running || starting)}
      onClick={() => setAsking("stop")}
    >
      Stop split
    </Button>
  );
  const spin = <CircleNotchIcon size={14} weight="bold" className="animate-spin" />;
  const warn = <WarningIcon size={14} weight="bold" />;

  return (
    <div className="space-y-4">
      {split.error ? (
        <StatusNote label="Traffic split" tone="danger" icon={warn} title={split.error} />
      ) : null}
      {starting && !split.error ? (
        <StatusNote label="Traffic split" tone="progress" icon={spin} title={`Starting ${nameOf(next)}`}>
          Everyone stays on {nameOf(live)} until it's ready.
        </StatusNote>
      ) : split.state === "finishing" ? (
        <StatusNote label="Traffic split" tone="progress" icon={spin} title={`Sending everyone to ${nameOf(next)}`}>
          The split ends once it runs everywhere.
        </StatusNote>
      ) : split.state === "stopping" ? (
        <StatusNote label="Traffic split" tone="progress" icon={spin} title="Ending the split" />
      ) : worse && numbers ? (
        <StatusNote
          label="Traffic split"
          tone="warning"
          icon={warn}
          title="The new version has more errors"
          action={stop}
        >
          {pct(numbers.new.errorRate ?? 0, 1)} of its requests fail, against{" "}
          {pct(numbers.current.errorRate ?? 0, 1)} on the current version.
        </StatusNote>
      ) : null}
      <Panel
        title="Traffic split"
        actions={
          numbers?.countedFrom ? (
            <span className="text-[12px] text-muted-foreground">
              Counted since {timeAgo(numbers.countedFrom)}
            </span>
          ) : null
        }
      >
        <div className="px-4 pt-4 pb-1">
          <div
            role="img"
            aria-label={`${100 - now}% on the current version, ${now}% on the new one`}
            className="flex h-2.5 gap-0.5 overflow-hidden rounded-full"
          >
            <span className="bg-foreground/30 transition-[flex-grow] duration-300" style={{ flexGrow: 100 - now }} />
            <span className="bg-info transition-[flex-grow] duration-300" style={{ flexGrow: now }} />
          </div>
        </div>
        <div className="grid divide-divider max-sm:divide-y sm:grid-cols-2 sm:divide-x">
          <Version d={live} isNew={false} percent={100 - now} numbers={numbers?.current} bad={false} />
          <Version d={next} isNew percent={now} numbers={numbers?.new} bad={worse} />
        </div>
        <div className="flex flex-wrap items-center gap-3 border-t border-divider px-4 py-3">
          <p className="min-w-40 flex-1 text-[13px] font-medium">Visitors on the new version</p>
          <SharePicker value={share} onChange={setPicked} />
          <Button
            size="sm"
            variant="secondary"
            disabled={busy || share === split.percent || !(running || starting)}
            onClick={() =>
              void run(async () => {
                if (await api.setSplit(app.id, share)) setPicked(null);
              })
            }
          >
            {share === split.percent ? "Change" : `Change to ${share}%`}
          </Button>
        </div>
        <div className="flex flex-wrap items-center justify-end gap-3 border-t border-divider px-4 py-3">
          <p className="min-w-40 flex-1 text-[12.5px] text-muted-foreground">
            {app.source.type === "git" && app.source.autoDeploy ? (
              <>
                A push to <span className="font-mono">{app.source.branch}</span> replaces the new
                version and keeps the share.
              </>
            ) : null}
          </p>
          {stop}
          <Button size="sm" disabled={busy || !running || !!rolling} onClick={() => setAsking("finish")}>
            Send everyone to new
          </Button>
        </div>
      </Panel>
      <ConfirmDialog
        open={asking === "stop"}
        onClose={() => setAsking(null)}
        title="Stop the split?"
        description={
          starting
            ? "The new version is removed. Nobody has got it yet."
            : `Everyone goes back to ${nameOf(live)}. The new version is removed.`
        }
        confirmLabel="Stop split"
        onConfirm={() => void run(() => api.stopSplit(app.id))}
      />
      <ConfirmDialog
        open={asking === "finish"}
        onClose={() => setAsking(null)}
        tone="primary"
        title="Send everyone to the new version?"
        description={`${nameOf(next)} becomes the current version. You can roll back to ${nameOf(live)} later.`}
        confirmLabel="Send everyone"
        onConfirm={() => void run(() => api.finishSplit(app.id))}
      />
    </div>
  );
}
