import {
  ArrowCircleUpIcon,
  ArrowClockwiseIcon,
  ArrowSquareOutIcon,
  ArrowsClockwiseIcon,
  BinocularsIcon,
  CalendarDotsIcon,
  ChartBarIcon,
  CheckCircleIcon,
  CircleNotchIcon,
  ClockCounterClockwiseIcon,
  ClockIcon,
  CloudArrowUpIcon,
  DatabaseIcon,
  InfoIcon,
  LockSimpleIcon,
  MagnifyingGlassIcon,
  PackageIcon,
  TagIcon,
  WarningCircleIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { type ReactNode, useState } from "react";
import { Badge, LabelRow, type Tone } from "~/components/ui/Badge";
import { Link } from "@tanstack/react-router";
import { Button, buttonClass } from "~/components/ui/Button";
import { Dialog } from "~/components/ui/Dialog";
import { optionClass, Select, Switch } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { StatGrid, StatTile } from "~/components/ui/Stat";
import { StatusNote } from "~/components/ui/StatusNote";
import { dateTime, timeAgo } from "~/lib/pyo/format";
import { Linked, Markdown, withoutBeforeYouUpdate } from "~/lib/pyo/markdown";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import { dialogView, notUpdated } from "~/lib/pyo/updateRuns";
import type {
  UpdateRun,
  UpdateSettings,
  Updates,
} from "~/lib/pyo/types";
import { Arrow } from "~/components/ui/Arrow";
import { useHosted } from "~/components/pyo/Managed";
import { MenuPath } from "~/components/ui/MenuPath";

/** Said wherever an update moves databases to new images. */
export const DATABASES_RESTART = "Restarts your databases once";

// Updates of Pyo itself: the version it runs, the latest release, how it
// updates (an admin, or automatically in a weekly window) and the update
// dialog listing everything that changes. Installation-wide, for its admin.

const DAYS: { value: UpdateSettings["days"][number]; label: string }[] = [
  { value: "mon", label: "Mon" },
  { value: "tue", label: "Tue" },
  { value: "wed", label: "Wed" },
  { value: "thu", label: "Thu" },
  { value: "fri", label: "Fri" },
  { value: "sat", label: "Sat" },
  { value: "sun", label: "Sun" },
];

const RUN: Record<UpdateRun["status"], { tone: Tone; label: string }> = {
  pyo: { tone: "progress", label: "Updating Pyo" },
  agents: { tone: "progress", label: "Updating agents" },
  succeeded: { tone: "success", label: "Done" },
  partial: { tone: "warning", label: "Partly done" },
  failed: { tone: "danger", label: "Failed" },
};

/**
 * For the admin: whether there's something to update (for a quiet dot).
 * Never on a hosted Pyo, where the Pyo team updates it.
 */
export function useUpdateAvailable() {
  const u = usePyo().updates;
  const hosted = useHosted();
  return hosted === false && !!u && (u.available || !!u.active);
}

export function UpdatesSection() {
  const s = usePyo();
  const u = s.updates;
  const [open, setOpen] = useState(false);
  if (!s.user.isAdmin || !u)
    return (
      <Footnotes
        items={[{ icon: LockSimpleIcon, text: "Only the installation's admin updates Pyo." }]}
      />
    );
  const { mode, days, hour } = u.settings;
  return (
    <>
      <Version u={u} onOpen={() => setOpen(true)} />
      <UpdateWindow key={JSON.stringify([mode, days, hour])} u={u} />
      <ReleaseChecks u={u} />
      {u.history.length ? <History runs={u.history} /> : null}
      <UpdateDialog u={u} open={open} onClose={() => setOpen(false)} />
    </>
  );
}

function Version({ u, onOpen }: { u: Updates; onOpen: () => void }) {
  const [checking, setChecking] = useState(false);
  const check = async () => {
    setChecking(true);
    const res = await api.checkForUpdates();
    setChecking(false);
    if (!res) return;
    if (res.error)
      toast({ tone: "error", title: "Couldn't check", description: res.error });
    else
      toast({
        title: res.version ? `Latest release: ${res.version}` : "No releases yet",
      });
  };
  const latest = u.latest?.version;
  return (
    <Section
      label="Version"
      icon={TagIcon}
      actions={
        u.checksOffByEnv ? undefined : (
          <Button size="xs" variant="secondary" onClick={check} disabled={checking}>
            <ArrowClockwiseIcon size={13} className={checking ? "animate-spin" : ""} />
            Check now
          </Button>
        )
      }
    >
      <StatGrid cols="grid-cols-1 sm:grid-cols-3">
        <StatTile label="Running" value={u.current} />
        <StatTile
          label="Latest release"
          value={
            latest ? (
              <a
                href={u.latest?.url}
                target="_blank"
                rel="noreferrer"
                className="inline-flex items-center gap-1.5 hover:text-primary"
              >
                {latest}
                <ArrowSquareOutIcon size={13} aria-hidden />
              </a>
            ) : (
              "Unknown"
            )
          }
        />
        <StatTile
          label="Last checked"
          value={
            u.checksOffByEnv || !u.settings.check
              ? "Off"
              : u.checkedAt
                ? timeAgo(u.checkedAt)
                : "Not yet"
          }
          sub={u.checksOffByEnv ? "Set by PYO_UPDATE_CHECK" : undefined}
        />
      </StatGrid>
      {u.checkError ? (
        <StatusNote
          tone="warning"
          icon={<WarningIcon size={15} />}
          title="The last check didn't work"
        >
          {u.checkError}
        </StatusNote>
      ) : null}
      <Status u={u} onOpen={onOpen} />
    </Section>
  );
}

/** What's going on: an update running, one available, or nothing to do. */
function Status({ u, onOpen }: { u: Updates; onOpen: () => void }) {
  if (u.active)
    return (
      <StatusNote
        tone="progress"
        icon={<CircleNotchIcon size={15} className="animate-spin" />}
        title={`Updating to ${u.active.version}`}
        action={
          <Button size="sm" variant="secondary" onClick={onOpen}>
            Details
          </Button>
        }
      >
        {u.active.message ?? "Starting…"}
      </StatusNote>
    );
  const last = u.history[0];
  const lastFailed =
    last &&
    last.finishedAt &&
    (last.status === "failed" || last.status === "partial");
  if (u.available && u.latest && lastFailed && last.version === u.latest.version)
    return (
      <Ended
        run={last}
        held={u.autoHeld && u.settings.mode === "auto" ? u.autoHeld : undefined}
        action={
          <Button size="sm" onClick={onOpen}>
            {last.status === "failed" ? "Try again" : "Update now"}
          </Button>
        }
      />
    );
  if (u.available && u.latest)
    return (
      <StatusNote
        tone="neutral"
        icon={<CloudArrowUpIcon size={15} />}
        title={
          u.plan?.pyo.needed
            ? `Pyo ${u.latest.version} is available`
            : agentsBehind(u, u.latest.version)
        }
        action={
          <Button size="sm" onClick={onOpen}>
            Update now
          </Button>
        }
      >
        {u.autoHeld && u.settings.mode === "auto"
          ? u.autoHeld
          : u.settings.mode === "auto"
            ? `It's applied automatically in the next window (${windowText(u.settings)}), or now.`
            : "See what changes before you update."}
        {u.plan?.databasesRestart ? ` ${DATABASES_RESTART}.` : ""}
      </StatusNote>
    );
  if (lastFailed) return <Ended run={last} />;
  if (u.latest)
    return (
      <StatusNote
        tone="success"
        icon={<CheckCircleIcon size={15} />}
        title="Up to date"
      >
        Pyo and its agents run the latest release.
      </StatusNote>
    );
  return null;
}

/** How a run ended. */
function Ended({ run, held, action }: { run: UpdateRun; held?: string; action?: ReactNode }) {
  const done = run.status === "succeeded";
  return (
    <StatusNote
      tone={done ? "success" : run.status === "failed" ? "danger" : "warning"}
      icon={done ? <CheckCircleIcon size={15} /> : <WarningCircleIcon size={15} />}
      title={
        done
          ? `Updated to ${run.version}`
          : `Updating to ${run.version} ${run.status === "failed" ? "failed" : "didn't finish everywhere"}`
      }
      action={action}
    >
      {run.message}
      {held ? ` ${held}` : ""}
      <Reasons run={run} />
    </StatusNote>
  );
}

/** Why each agent a run left behind didn't move. */
function Reasons({ run }: { run: UpdateRun }) {
  const left = notUpdated(run);
  if (!left.length) return null;
  return (
    <ul className="mt-1.5 list-disc space-y-1 pl-4 text-[12px] text-muted-foreground">
      {left.map((a) => (
        <li key={a.clusterId} className="break-words">
          <span className="font-medium text-foreground/85">{a.name}</span>: {a.why}
        </li>
      ))}
    </ul>
  );
}

function windowText(s: UpdateSettings) {
  const days = DAYS.filter((d) => s.days.includes(d.value))
    .map((d) => d.label)
    .join(", ");
  return `${days || "no day"} ${String(s.hour).padStart(2, "0")}:00 UTC`;
}

/** Manual or automatic, and the weekly window automatic updates run in. Saved together. */
function UpdateWindow({ u }: { u: Updates }) {
  const { mode, days, hour } = u.settings;
  const saved = { mode, days, hour };
  const [f, setF] = useState(saved);
  const [saving, setSaving] = useState(false);
  const set = (p: Partial<typeof saved>) => setF((x) => ({ ...x, ...p }));
  const dirty = JSON.stringify(f) !== JSON.stringify(saved);
  const auto = f.mode === "auto";
  const save = async () => {
    setSaving(true);
    const res = await api.saveUpdateSettings({ ...u.settings, ...f });
    setSaving(false);
    if (res?.ok) toast({ title: "Saved" });
  };
  const toggleDay = (d: UpdateSettings["days"][number]) =>
    set({
      days: f.days.includes(d)
        ? f.days.filter((x) => x !== d)
        : DAYS.map((x) => x.value).filter((x) => x === d || f.days.includes(x)),
    });
  return (
    <Section label="How Pyo updates" icon={ArrowsClockwiseIcon}>
      <Group>
        <Row
          icon={ArrowCircleUpIcon}
          title="Updates"
          subtitle={auto ? "Applied in the window below." : "You choose when."}
          right={
            <Select
              aria-label="Updates"
              className="w-40"
              value={f.mode}
              onChange={(e) => set({ mode: e.target.value as UpdateSettings["mode"] })}
            >
              <option value="manual">Manual</option>
              <option value="auto">Automatic</option>
            </Select>
          }
        />
        {auto ? (
          <Row icon={CalendarDotsIcon} title="Days" subtitle="Days are in UTC.">
            <div role="group" aria-label="Days" className="flex flex-wrap gap-1">
              {DAYS.map((d) => {
                const on = f.days.includes(d.value);
                return (
                  <button
                    key={d.value}
                    type="button"
                    aria-pressed={on}
                    onClick={() => toggleDay(d.value)}
                    className={`${optionClass({ selected: on, pill: true })} h-7 px-2.5 text-[12px] font-medium ${on ? "text-foreground" : "text-muted-foreground hover:text-foreground"}`}
                  >
                    {d.label}
                  </button>
                );
              })}
            </div>
          </Row>
        ) : null}
        {auto ? (
          <Row
            icon={ClockIcon}
            title="Time"
            subtitle="The window is this one hour, in UTC."
            right={
              <Select
                aria-label="Time (UTC)"
                className="w-40"
                value={String(f.hour)}
                onChange={(e) => set({ hour: Number(e.target.value) })}
              >
                {Array.from({ length: 24 }, (_, h) => (
                  <option key={h} value={h}>
                    {String(h).padStart(2, "0")}:00
                  </option>
                ))}
              </Select>
            }
          />
        ) : null}
      </Group>
      {dirty ? (
        <SaveBar
          disabled={saving || (auto && !f.days.length)}
          onDiscard={() => setF(saved)}
          onSave={() => void save()}
        />
      ) : null}
      <Footnotes
        items={
          auto
            ? [
                ...(f.days.length ? [] : [{ icon: WarningIcon, text: "Pick at least one day." }]),
                {
                  icon: InfoIcon,
                  text: "A release waits for an admin when it must be started manually, needs another version first, or failed before.",
                },
              ]
            : []
        }
      />
    </Section>
  );
}

/** Looking for releases and the usage counts sent with each look. Each saves when changed. */
function ReleaseChecks({ u }: { u: Updates }) {
  const off = u.checksOffByEnv;
  const save = async (change: Partial<UpdateSettings>, title: string) => {
    const res = await api.saveUpdateSettings({ ...u.settings, ...change });
    if (res?.ok) toast({ title });
  };
  return (
    <Section label="Release checks" icon={MagnifyingGlassIcon}>
      <Group>
        <Row
          icon={BinocularsIcon}
          title="Look for new releases"
          subtitle="Every 6 hours, through api.pyo.dev or from GitHub."
          right={
            <Switch
              ariaLabel="Look for new releases"
              checked={u.settings.check && !off}
              disabled={off}
              onChange={(check) =>
                void save({ check }, check ? "Release checks on" : "Release checks off")
              }
            />
          }
        />
        <Row
          icon={ChartBarIcon}
          title="Send anonymous usage counts"
          subtitle="A random ID and Pyo's version, with each check."
          right={
            <Switch
              ariaLabel="Send anonymous usage counts"
              checked={u.settings.usage && u.settings.check && !off}
              disabled={!u.settings.check || off}
              onChange={(usage) =>
                void save({ usage }, usage ? "Usage counts on" : "Usage counts off")
              }
            />
          }
        />
      </Group>
      <Footnotes
        items={[
          ...(off
            ? [{ icon: LockSimpleIcon, text: "Turned off for this installation with PYO_UPDATE_CHECK=off." }]
            : []),
          { icon: InfoIcon, text: "Usage counts include nothing that names this server." },
        ]}
      />
    </Section>
  );
}

function History({ runs }: { runs: UpdateRun[] }) {
  return (
    <Section label="Recent updates" icon={ClockCounterClockwiseIcon}>
      <Group>
        {runs.map((r) => (
          <Row
            key={r.id}
            title={
              <LabelRow>
                <span className="font-mono">
                  {r.fromVersion}
                  <Arrow />
                  {r.version}
                </span>
                <Badge tone={RUN[r.status].tone}>{RUN[r.status].label}</Badge>
              </LabelRow>
            }
            subtitle={
              <LabelRow>
                {dateTime(r.createdAt)}
                <Badge>
                  {r.trigger === "auto" ? "Automatic" : (r.startedBy ?? "An admin")}
                </Badge>
              </LabelRow>
            }
          >
            {r.message ? (
              <p className="break-words text-[12px] text-muted-foreground">{r.message}</p>
            ) : null}
            <Reasons run={r} />
          </Row>
        ))}
      </Group>
    </Section>
  );
}

/** Everything an update changes, what to know first, then the button. */
export function UpdateDialog({
  u,
  open,
  onClose,
}: {
  u: Updates;
  open: boolean;
  onClose: () => void;
}) {
  const [starting, setStarting] = useState(false);
  // The run it's open for, to say how it ended.
  const [watched, setWatched] = useState<string | null>(null);
  if (open && u.active && u.active.id !== watched) setWatched(u.active.id);
  if (!open && watched) setWatched(null);
  const { ended, form } = dialogView(u, watched);
  const latest = u.latest;
  const plan = u.plan;
  const start = async () => {
    if (!latest) return;
    setStarting(true);
    const res = await api.startUpdate(latest.version);
    setStarting(false);
    if (res?.ok)
      toast({
        title: `Updating to ${latest.version}`,
        description: "Pyo keeps running while it updates.",
      });
  };
  const active = u.active;
  // Once it's over, they're only in the release notes below.
  const notices = (active || form) && latest ? latest.beforeYouUpdate : [];
  return (
    <Dialog
      open={open}
      onClose={onClose}
      width="max-w-2xl"
      bare
      title={
        active
          ? `Updating to ${active.version}`
          : ended && !form
            ? `Pyo ${ended.version}`
            : latest
              ? `Update to Pyo ${latest.version}`
              : "Updates"
      }
      description={
        latest?.publishedAt
          ? `Released ${dateTime(Date.parse(latest.publishedAt))}.`
          : undefined
      }
      footer={
        !form ? (
          <Button variant="secondary" onClick={onClose}>
            Close
          </Button>
        ) : (
          <>
            <Button variant="secondary" onClick={onClose}>
              Cancel
            </Button>
            <Button
              onClick={start}
              disabled={starting || !u.available || u.blockers.length > 0}
            >
              {latest ? `Update to ${latest.version}` : "Update"}
            </Button>
          </>
        )
      }
    >
      {active ? <Progress run={active} /> : null}
      {ended ? <Ended run={ended} /> : null}
      {notices.length ? (
        <section
          aria-label="Before you update"
          className="rounded-lg border border-warning/30 bg-warning/[0.07] px-3 py-2.5 text-[13px] leading-5"
        >
          <p className="flex items-center gap-1.5 font-medium">
            <WarningIcon size={15} className="text-warning" />
            Before you update
          </p>
          <ul className="mt-1 list-disc space-y-1 pl-5 text-foreground/90">
            {notices.map((n) => (
              <li key={n} className="break-words">
                <Linked text={n} />
              </li>
            ))}
          </ul>
        </section>
      ) : null}
      {form && u.blockers.length ? (
        <StatusNote
          tone="danger"
          icon={<WarningCircleIcon size={15} />}
          title="This update can't start yet"
        >
          <ul className="list-disc space-y-1 pl-4">
            {u.blockers.map((b) => (
              <li key={b}>{b}</li>
            ))}
          </ul>
        </StatusNote>
      ) : null}
      {form && plan ? (
        <Section label="What changes">
          <Group>
            <ul className={ROWS}>
              <PlanRow
                name="Pyo (dashboard, API and background workers)"
                from={plan.pyo.from}
                to={plan.pyo.to}
                needed={plan.pyo.needed}
                note={
                  plan.pyo.needed
                    ? "Updates one replica at a time, so the dashboard stays up."
                    : undefined
                }
              />
              {plan.agents.map((a) => (
                <PlanRow
                  key={a.clusterId}
                  name={`Agent on ${a.name}${a.sameCluster ? " (Pyo's cluster)" : ""}`}
                  sub={a.team}
                  from={a.from || "unknown"}
                  to={a.to}
                  needed={a.needed}
                  note={
                    !a.needed
                      ? undefined
                      : !a.online
                        ? "Not reachable now, so it's skipped. Update it later."
                        : !a.canUpdate
                          ? "Can't update itself. Skipped, with steps to do it by hand."
                          : "Restarts on the new version. Services keep running."
                  }
                  warn={a.needed && (!a.online || !a.canUpdate)}
                />
              ))}
              {plan.builders.map((b) => (
                <PlanRow
                  key={b.id}
                  name={`Builder ${b.name}`}
                  sub={b.team}
                  from={b.from || "unknown"}
                  to={b.to}
                  needed={b.needed}
                  note={
                    b.needed
                      ? "Moves to the new builder image after its current build."
                      : undefined
                  }
                />
              ))}
              {plan.databasesRestart ? (
                <li className={PLAN_ROW}>
                  <WarningIcon size={15} className="mt-0.5 shrink-0 text-warning" />
                  <p className="min-w-0 flex-1 font-medium">{DATABASES_RESTART}</p>
                </li>
              ) : null}
              <li className={PLAN_ROW}>
                <DatabaseIcon size={15} className="mt-0.5 shrink-0 text-muted-foreground" />
                <div className="min-w-0 flex-1">
                  <p className="font-medium">Database</p>
                  <p className="text-[12px] text-muted-foreground">
                    {plan.migrations.length
                      ? `${plan.migrations.length} change${plan.migrations.length === 1 ? "" : "s"} (${plan.migrations.join(", ")}). They keep the running version working, so it's safe to roll back.`
                      : "No changes."}
                  </p>
                </div>
              </li>
            </ul>
          </Group>
          <Footnotes
            items={
              plan.platformImages.length
                ? [{ icon: PackageIcon, text: `Platform: ${plan.platformImages.join(", ")}.` }]
                : []
            }
          />
        </Section>
      ) : null}
      {form ? <BackupHint u={u} /> : null}
      {latest?.notes ? (
        <Section
          label="Release notes"
          actions={
            <a
              href={latest.url}
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1 text-[12px] text-muted-foreground hover:text-foreground"
            >
              On GitHub <ArrowSquareOutIcon size={12} aria-hidden />
            </a>
          }
        >
          <Markdown
            // The notices are in their own box above, so not twice.
            source={notices.length ? withoutBeforeYouUpdate(latest.notes) : latest.notes}
            className="max-h-64 overflow-y-auto break-words rounded-xl border border-frame-border bg-muted px-3.5 py-2.5 text-[12.5px] leading-5"
          />
        </Section>
      ) : null}
    </Dialog>
  );
}

/** A list inside a Group: the same hairlines between its items. */
const ROWS = "[&>*+*]:border-t [&>*+*]:border-divider";
const PLAN_ROW = "flex items-start gap-3 px-3 py-2.5 text-[13px]";

function PlanRow({
  name,
  sub,
  from,
  to,
  needed,
  note,
  warn,
}: {
  name: string;
  sub?: string;
  from: string;
  to: string;
  needed: boolean;
  note?: string;
  warn?: boolean;
}) {
  return (
    <li className={PLAN_ROW}>
      {needed ? (
        warn ? (
          <WarningIcon size={15} className="mt-0.5 shrink-0 text-warning" />
        ) : (
          <CloudArrowUpIcon size={15} className="mt-0.5 shrink-0 text-info" />
        )
      ) : (
        <CheckCircleIcon size={15} className="mt-0.5 shrink-0 text-success" />
      )}
      <div className="min-w-0 flex-1">
        <p className="font-medium">
          <LabelRow>
            {name}
            {sub ? <Badge>{sub}</Badge> : null}
          </LabelRow>
        </p>
        {note ? (
          <p className="text-[12px] text-muted-foreground">{note}</p>
        ) : null}
      </div>
      <span className="shrink-0 font-mono text-[12px] text-muted-foreground">
        {needed ? (
          <>
            {from}
            <Arrow />
            <span className="text-foreground">{to}</span>
          </>
        ) : (
          <>{to}, up to date</>
        )}
      </span>
    </li>
  );
}

/** The agents not on `version` yet, by name when there's one. */
function agentsBehind(u: Updates, version: string) {
  const behind = (u.plan?.agents ?? []).filter((a) => a.needed);
  if (behind.length === 1) return `The agent on ${behind[0].name} isn't on ${version} yet`;
  if (behind.length > 1) return `${behind.length} agents aren't on ${version} yet`;
  return `Agents aren't on ${version} yet`;
}

function BackupHint({ u }: { u: Updates }) {
  const last = u.backup.lastAt;
  const old = !last || Date.now() - last > 24 * 3600_000;
  return (
    <StatusNote
      tone={old ? "warning" : "neutral"}
      icon={<DatabaseIcon size={15} />}
      title={
        last
          ? `Pyo's data was last backed up ${timeAgo(last)}`
          : "Pyo's own data hasn't been backed up yet"
      }
      action={
        <Link
          to="/backups"
          className={buttonClass("secondary", "sm")}
        >
          Backups
        </Link>
      }
    >
      {old
        ? "Back up first. Database changes can't be undone."
        : "Less than a day old. You can restore from it if the update fails."}
    </StatusNote>
  );
}

function Progress({ run }: { run: UpdateRun }) {
  const agents = run.agents.filter((a) => a.state !== "none");
  const pyoDone = run.status !== "pyo";
  return (
    <section aria-label="Progress" aria-live="polite" className="space-y-2">
      <Group>
        <ol className={ROWS}>
          <Step
            state={pyoDone ? "done" : "running"}
            label={
              <>
                Pyo {run.fromVersion}
                <Arrow />
                {run.version}
              </>
            }
            note={pyoDone ? undefined : (run.message ?? undefined)}
          />
          {run.status === "pyo" ? (
            <Step state="waiting" label="Agents" />
          ) : agents.length ? (
            agents.map((a) => (
              <Step
                key={a.clusterId}
                state={
                  a.state === "done"
                    ? "done"
                    : a.state === "failed" || a.state === "skipped"
                      ? "failed"
                      : a.state === "sent"
                        ? "running"
                        : "waiting"
                }
                label={`Agent on ${a.name}`}
                note={a.message}
              />
            ))
          ) : (
            <Step state="running" label="Agents" />
          )}
        </ol>
      </Group>
      <Footnotes
        items={[
          {
            icon: InfoIcon,
            text: (
              <>
                You can close this. The update carries on, and{" "}
                <MenuPath steps={["Settings", "Updates"]} /> shows how it went.
              </>
            ),
          },
        ]}
      />
    </section>
  );
}

function Step({
  state,
  label,
  note,
}: {
  state: "done" | "running" | "waiting" | "failed";
  label: ReactNode;
  note?: string;
}) {
  const icon = {
    done: <CheckCircleIcon size={15} className="text-success" />,
    running: <CircleNotchIcon size={15} className="animate-spin text-info" />,
    waiting: <CircleNotchIcon size={15} className="text-muted-foreground/50" />,
    failed: <WarningCircleIcon size={15} className="text-destructive" />,
  }[state];
  return (
    <li className="flex items-start gap-2.5 px-3 py-2.5 text-[13px]">
      <span className="mt-0.5 shrink-0">{icon}</span>
      <div className="min-w-0">
        <p className="font-medium">{label}</p>
        {note ? (
          <p className="text-[12px] text-muted-foreground">{note}</p>
        ) : null}
      </div>
    </li>
  );
}
