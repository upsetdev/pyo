import { RouteTabs } from "~/components/ui/Table";
import { DeleteServiceDialog } from "~/components/pyo/VolumeDialogs";
import { routeTabs, serviceTabs } from "~/lib/pyo/tabs";
import {
  ArrowClockwiseIcon,
  ArrowUpRightIcon,
  ArrowsOutLineHorizontalIcon,
  ArrowsOutSimpleIcon,
  ArrowsSplitIcon,
  CaretDownIcon,
  ChartLineUpIcon,
  DotsThreeIcon,
  MinusIcon,
  PlusIcon,
  RocketLaunchIcon,
  StopIcon,
  TerminalWindowIcon,
  TrashIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { ReplicaPicker } from "~/components/pyo/ReplicaPicker";
import { SplitDialog, splitBlocked } from "~/components/pyo/TrafficSplit";
import { RoomNote } from "~/components/pyo/RoomNote";
import { AppLink } from "~/components/ui/AppLink";
import { bigChange, MAX_REPLICAS, serviceRoomWarning } from "~/lib/pyo/capacity";
import { copyIdItem } from "~/components/pyo/copyId";
import {
  createFileRoute,
  Link,
  Outlet,
  useNavigate,
} from "@tanstack/react-router";
import { useEffect, useRef, useState, type RefObject } from "react";
import { Button, ButtonLink, buttonClass } from "~/components/ui/Button";
import { ConfirmDialog, Dialog } from "~/components/ui/Dialog";
import { Field, Stepper, Switch } from "~/components/ui/Field";
import { Menu } from "~/components/ui/Menu";
import { EmptyState, Page, PageFrame } from "~/components/ui/Panel";
import { ServiceIcon } from "~/components/pyo/common";
import { Badge, Dot, LabelRow, serviceLabel, serviceTone } from "~/components/ui/Badge";
import { StatusNote } from "~/components/ui/StatusNote";
import {
  deploymentPath,
  activeDeploymentFor,
  api,
  desiredReplicas,
  usePyo,
  projectParams,
  servicePath,
  serviceIdOf,
} from "~/lib/pyo/store";
import { dismissToast, toast } from "~/lib/pyo/toast";
import type { Application } from "~/lib/pyo/types";
import { cpu, domainUrl, mem, timeAgo } from "~/lib/pyo/format";
import { seo } from "~/lib/seo";
import { teamPath, currentSlug } from "~/lib/pyo/paths";

export const Route = createFileRoute("/_app/$team/$projectId_/$serviceId")({
  head: () => ({ meta: seo({ title: "Service" }) }),
  component: AppLayout,
});

function AppLayout() {
  const serviceId = serviceIdOf(Route.useParams());
  const s = usePyo();
  const navigate = useNavigate();
  const [confirm, setConfirm] = useState<"stop" | "restart" | "delete" | null>(
    null,
  );
  const [scaling, setScaling] = useState(false);
  const scaleButton = useRef<HTMLButtonElement>(null);
  const [splitting, setSplitting] = useState(false);
  const app = s.services.find((a) => a.id === serviceId);

  // Saved settings that need a deploy: a toast that stays until it's handled,
  // with the deploy one click away.
  const unapplied =
    !!app &&
    app.teamId === s.currentTeamId &&
    app.pendingChanges &&
    !app.split &&
    !activeDeploymentFor(s, app.id);
  useEffect(() => {
    if (!unapplied) return;
    const id = toast({
      tone: "warning",
      title: "Changes not live yet",
      description: "Redeploy to apply them.",
      timeout: null,
      action: {
        label: "Redeploy",
        onClick: () => {
          const deployment = api.deploy(serviceId, { trigger: "config_change" });
          void navigate({
            href: teamPath(currentSlug(), deploymentPath(deployment)),
          });
        },
      },
    });
    return () => dismissToast(id);
  }, [unapplied, serviceId, navigate]);

  if (!app || app.teamId !== s.currentTeamId)
    return (
      <Page>
        <EmptyState
          icon={RocketLaunchIcon}
          title="Service not found"
          description={
            app ? "It belongs to another team." : "It may have been deleted."
          }
          action={
            app ? (
              <Button size="sm" onClick={() => api.switchTeam(app.teamId)}>
                Switch team
              </Button>
            ) : (
              <ButtonLink href="/projects" size="sm" variant="secondary">
                Projects
              </ButtonLink>
            )
          }
        />
      </Page>
    );

  const project = s.projects.find((p) => p.id === app.projectId);
  const parent = app.previewOf
    ? s.services.find((a) => a.id === app.previewOf)
    : undefined;
  const cluster = s.clusters.find((c) => c.id === app.clusterId);
  const active = activeDeploymentFor(s, app.id);
  const current = !!app.currentDeploymentId;
  const base = servicePath(app.id);

  const deploy = () => {
    const id = api.deploy(app.id, {
      trigger: app.pendingChanges ? "config_change" : "redeploy",
    });
    void navigate({ href: teamPath(currentSlug(), deploymentPath(id)) });
  };

  const domain = app.domains.find((d) => d.status === "active");
  const cron = app.workloadKind === "CronJob";
  const stopped = app.status === "stopped";
  const live = s.deployments.find((d) => d.id === app.currentDeploymentId);
  // A split's new version is listed with them.
  const deployments = s.deployments.filter(
    (d) => d.serviceId === app.id || d.serviceId === app.split?.newServiceId,
  ).length;
  const tabs = routeTabs(serviceTabs(app), base).map((tab) =>
    tab.to === `${base}/deployments` && deployments ? { ...tab, count: deployments } : tab,
  );
  const projectLink = project ? (
    <Link
      to="/$team/$projectId"
      params={{ team: currentSlug(), ...projectParams(project.id) }}
      className="hover:text-foreground"
    >
      {project.name}
    </Link>
  ) : (
    "Deleted project"
  );

  return (
    <PageFrame wide>
      {/* Who it is and how it's doing on the left, what to do with it on the right
          (under it on a phone). */}
      <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-4">
        <div className="min-w-0 space-y-3">
          <div className="flex min-w-0 items-center gap-3.5">
            <ServiceIcon app={app} size="lg" />
            <div className="min-w-0">
              <h1 className="truncate text-[24px] font-semibold leading-tight tracking-tight">{app.name}</h1>
              {domain ? (
                <a
                  href={domainUrl(domain)}
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex max-w-full items-center gap-1 font-mono text-[12.5px] text-muted-foreground transition-colors hover:text-foreground"
                >
                  <span className="truncate">{domain.hostname}</span>
                  <ArrowUpRightIcon size={11} className="shrink-0" />
                </a>
              ) : (
                <p className="truncate font-mono text-[12.5px] text-muted-foreground">
                  {cron ? `${app.schedule} UTC` : `${app.name}.${project?.namespace ?? "default"}`}
                </p>
              )}
            </div>
          </div>
          <p className="flex flex-wrap items-center gap-x-4 gap-y-1 text-[13px] text-muted-foreground">
            <span className="inline-flex items-center gap-2 text-foreground">
              <Dot tone={serviceTone[app.status]} /> {serviceLabel[app.status]}
            </span>
            <LabelRow>
              {parent ? (
                <>
                  <span>
                    {parent.split?.newServiceId === app.id ? "New version of" : "Preview of"}{" "}
                    <AppLink
                      href={servicePath(parent.id, parent.split?.newServiceId === app.id ? "deployments" : "previews")} className="hover:text-foreground">
                      {parent.name}
                    </AppLink>
                  </span>
                  <Badge>{projectLink}</Badge>
                </>
              ) : (
                projectLink
              )}
              {cluster ? (
                <Badge>
                  <Link
                    to="/$team/clusters/$clusterId"
                    params={{ team: currentSlug(), clusterId: cluster.name }}
                    className="hover:text-foreground"
                  >
                    {cluster.name}
                  </Link>
                </Badge>
              ) : null}
            </LabelRow>
            {app.split ? (
              <AppLink href={`${base}/deployments`} className="rounded-md hover:brightness-110">
                <Badge tone={app.split.error ? "danger" : "info"}>
                  {app.split.state === "starting"
                    ? app.split.error
                      ? "Split: didn't start"
                      : "Split: starting"
                    : `Split: ${app.split.percent}% on new`}
                </Badge>
              </AppLink>
            ) : null}
            {live ? <span>Deployed {timeAgo(live.finishedAt ?? live.createdAt)}</span> : null}
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          {active ? (
            <ButtonLink href={deploymentPath(active.id)} size="sm" variant="secondary">
              View rollout
            </ButtonLink>
          ) : stopped || cron || app.previewOf ? (
            <Button size="sm" onClick={deploy}>
              <RocketLaunchIcon size={14} /> {stopped ? "Start" : "Deploy"}
            </Button>
          ) : (
            <span className="inline-flex" title={app.split ? "End the traffic split first" : undefined}>
              <Button size="sm" className="rounded-r-none pr-2.5" disabled={!!app.split} onClick={deploy}>
                <RocketLaunchIcon size={14} /> Deploy
              </Button>
              <Menu
                label="More ways to deploy"
                items={[
                  {
                    label: "Deploy to everyone",
                    icon: <RocketLaunchIcon size={14} />,
                    onSelect: deploy,
                  },
                  {
                    label: "Split traffic",
                    icon: <ArrowsSplitIcon size={14} />,
                    disabled: !!splitBlocked(s, app),
                    hint: splitBlocked(s, app),
                    onSelect: () => setSplitting(true),
                  },
                ]}
                trigger={(t) => (
                  <Button {...t} size="sm" className="rounded-l-none border-l border-l-primary-foreground/25 px-2" disabled={!!app.split}>
                    <CaretDownIcon size={12} weight="bold" />
                  </Button>
                )}
              />
            </span>
          )}
          {current ? (
            <Button
              size="sm"
              variant="secondary"
              disabled={stopped || !!active}
              onClick={() => setConfirm("restart")}
            >
              <ArrowClockwiseIcon size={13} /> {cron ? "Run now" : "Restart"}
            </Button>
          ) : null}
          {current && !cron ? (
            <Button
              ref={scaleButton}
              size="sm"
              variant="secondary"
              aria-haspopup="dialog"
              aria-expanded={scaling}
              disabled={!!active}
              title={active ? "A deploy is running" : "Change how many replicas run"}
              onClick={() => setScaling(true)}
            >
              <ArrowsOutSimpleIcon size={13} /> Scale
            </Button>
          ) : null}
          <Menu
            label="More actions"
            items={[
              ...(current && !stopped && !cron
                ? [
                    {
                      label: "Terminal",
                      icon: <TerminalWindowIcon size={14} />,
                      href: `${base}/terminal`,
                    },
                  ]
                : []),
              {
                label: cron ? "Pause" : "Stop",
                icon: <StopIcon size={14} />,
                disabled: stopped || !!active || !!app.split,
                hint: app.split ? "Traffic is split" : undefined,
                onSelect: () => setConfirm("stop"),
              },
              ...(!cron && app.domains.length
                ? [
                    {
                      label: "View analytics",
                      icon: <ChartLineUpIcon size={14} />,
                      href: `${base}/analytics`,
                    },
                  ]
                : []),
              copyIdItem("Service", app.id),
              copyIdItem("Project", app.projectId),
              { type: "separator" as const },
              {
                label: "Delete",
                icon: <TrashIcon size={14} />,
                danger: true,
                onSelect: () => setConfirm("delete"),
              },
            ]}
            trigger={(t) => (
              <Button {...t} variant="secondary" size="icon">
                <DotsThreeIcon size={16} weight="bold" />
              </Button>
            )}
          />
        </div>
      </div>
      <div className="mt-6 space-y-4 empty:hidden">
        {app.deleteError ? (
          <StatusNote
            label="Delete failed"
            tone="danger"
            icon={<WarningIcon size={14} weight="bold" />}
            title={app.deleteError}
            action={
              <Button size="sm" variant="secondary" onClick={() => setConfirm("delete")}>
                Delete
              </Button>
            }
          />
        ) : null}
      </div>
      <div className="mt-6">
        <RouteTabs label="Service sections" tabs={tabs} />
      </div>
      <div className="mt-7">
        <Outlet />
      </div>
      <ScaleDialog
        key={String(scaling)}
        app={app}
        open={scaling}
        onClose={() => setScaling(false)}
        anchor={scaleButton}
      />
      <SplitDialog
        key={`split-${splitting}`}
        app={app}
        open={splitting}
        onClose={() => setSplitting(false)}
        onStarted={() => navigate({ href: teamPath(currentSlug(), `${base}/deployments`) })}
      />
      <ConfirmDialog
        open={confirm === "restart"}
        onClose={() => setConfirm(null)}
        tone="primary"
        title={
          app.workloadKind === "CronJob"
            ? `Run ${app.name} now?`
            : `Restart ${app.name}?`
        }
        description="One replica at a time."
        confirmLabel={app.workloadKind === "CronJob" ? "Run now" : "Restart"}
        onConfirm={() => api.restartService(app.id)}
      />
      <ConfirmDialog
        open={confirm === "stop"}
        onClose={() => setConfirm(null)}
        title={`Stop ${app.name}?`}
        description="Scales to zero. Data and settings are kept."
        confirmLabel={app.workloadKind === "CronJob" ? "Pause" : "Stop"}
        onConfirm={() => {
          api.stopService(app.id);
          toast({ title: `Stopping ${app.name}` });
        }}
      />
      <DeleteServiceDialog
        open={confirm === "delete"}
        onClose={() => setConfirm(null)}
        app={app}
        onDeleted={() =>
          navigate({
            to: "/$team/$projectId",
            params: { team: currentSlug(), ...projectParams(app.projectId) },
          })
        }
      />
    </PageFrame>
  );
}

/**
 * How many replicas run: a number you pick, or a range Pyo moves within as CPU
 * use changes. Applied in place: running pods aren't restarted.
 */
function ScaleDialog({
  app,
  open,
  onClose,
  anchor,
}: {
  app: Application;
  open: boolean;
  onClose: () => void;
  /** The Scale button, which it opens under. */
  anchor: RefObject<HTMLButtonElement | null>;
}) {
  const s = usePyo();
  const stopped = app.status === "stopped";
  const live = desiredReplicas(app);
  const [n, setN] = useState(
    stopped ? (app.autoscale?.min ?? 1) : app.replicas,
  );
  const [auto, setAuto] = useState(!!app.autoscale);
  const [min, setMin] = useState(app.autoscale?.min ?? Math.max(1, live));
  const [max, setMax] = useState(app.autoscale?.max ?? Math.max(1, live) * 3);
  const [targetCpu, setTargetCpu] = useState(app.autoscale?.targetCpu ?? 70);
  const [byMemory, setByMemory] = useState(!!app.autoscale?.targetMemory);
  const [targetMemory, setTargetMemory] = useState(
    app.autoscale?.targetMemory ?? 80,
  );
  const [saving, setSaving] = useState(false);
  const single =
    app.workloadKind === "StatefulSet" ||
    s.volumes.some((v) => v.serviceId === app.id);
  const gpus = app.resources.gpu ?? 0;
  const autoscaling = auto && !stopped;
  const turningOff = !!app.autoscale && !auto && !stopped;
  const invalid =
    !(min >= 1 && max <= MAX_REPLICAS && min < max) ||
    !(targetCpu >= 10 && targetCpu <= 95) ||
    (byMemory && !(targetMemory >= 10 && targetMemory <= 95));
  const same = autoscaling
    ? !!app.autoscale &&
      app.autoscale.min === min &&
      app.autoscale.max === max &&
      app.autoscale.targetCpu === targetCpu &&
      (app.autoscale.targetMemory ?? null) === (byMemory ? targetMemory : null)
    : !stopped && !turningOff && n === app.replicas;
  const blocked = same || saving || (autoscaling && invalid);
  // Accepted either way: replicas that don't fit wait for room.
  const roomNote = autoscaling
    ? invalid
      ? null
      : serviceRoomWarning(s.servers, app, max, "upTo")
    : turningOff
      ? null
      : serviceRoomWarning(s.servers, app, n);
  const perPod = `${cpu(app.resources.cpuLimit)} and ${mem(app.resources.memoryLimit)}`;
  // A very large change asks first (the API holds it back otherwise).
  const big = autoscaling
    ? invalid
      ? null
      : bigChange(s.servers, app, max, app.autoscale?.max ?? (stopped ? 0 : live), "upTo")
    : turningOff
      ? null
      : bigChange(s.servers, app, n, stopped ? 0 : app.replicas);
  const [asking, setAsking] = useState<{ title: string; body: string } | null>(null);
  return (
    <Dialog
      open={open}
      onClose={onClose}
      anchor={anchor}
      width="max-w-[400px]"
      title={asking ? asking.title : `Scale ${app.name}`}
      description={
        asking
          ? asking.body
          : stopped
            ? "It's stopped. Pick how many replicas to start."
            : "Running replicas keep serving."
      }
      onSubmit={async () => {
        if (blocked) return;
        if (big && !asking) {
          setAsking(big);
          return;
        }
        const confirm = !!asking;
        setSaving(true);
        const ok = autoscaling
          ? await api.setAutoscale(
              app.id,
              {
                min,
                max,
                targetCpu,
                ...(byMemory ? { targetMemory } : {}),
              },
              confirm,
            )
          : turningOff
            ? await api.setAutoscale(app.id, null)
            : await api.scaleService(app.id, n, confirm);
        setSaving(false);
        setAsking(null);
        if (!ok) return;
        const warning = typeof ok.warning === "string" ? ok.warning : undefined;
        toast({
          title: autoscaling
            ? `Autoscaling ${app.name} between ${min} and ${max}`
            : turningOff
              ? `Stopped autoscaling ${app.name}`
              : `Scaling ${app.name} to ${n}`,
          ...(warning ? { description: warning, tone: "warning" as const } : {}),
        });
        onClose();
      }}
      footer={
        <>
          <Button
            variant="ghost"
            size="sm"
            onClick={asking ? () => setAsking(null) : onClose}
          >
            Cancel
          </Button>
          <Button type="submit" size="sm" disabled={blocked}>
            {saving
              ? "Saving…"
              : asking
                ? autoscaling
                  ? "Autoscale"
                  : "Scale"
                : autoscaling
                ? "Save autoscaling"
                : turningOff
                  ? "Turn off autoscaling"
                  : stopped
                    ? `Start ${n}`
                    : `Scale to ${n}`}
          </Button>
        </>
      }
    >
      <div className="space-y-5" hidden={!!asking}>
        {stopped ? null : (
          <Switch
            checked={auto}
            onChange={setAuto}
            disabled={(single || gpus > 0) && !app.autoscale}
            label="Autoscale"
            description={
              single
                ? "Services with a volume can't autoscale."
                : gpus > 0
                  ? "Services with GPUs can't autoscale."
                  : "Add and remove replicas as CPU use changes."
            }
          />
        )}
        {autoscaling ? (
          <div className="space-y-4">
            <div className="grid grid-cols-3 gap-3">
              <Field label="Minimum">
                {(p) => (
                  <Stepper {...p} min={1} max={MAX_REPLICAS - 1} value={min} onChange={setMin} />
                )}
              </Field>
              <Field label="Maximum">
                {(p) => (
                  <Stepper {...p} min={2} max={MAX_REPLICAS} value={max} onChange={setMax} />
                )}
              </Field>
              <Field label="CPU target (%)">
                {(p) => (
                  <Stepper {...p} min={10} max={95} step={5} suffix="%" value={targetCpu} onChange={setTargetCpu} />
                )}
              </Field>
            </div>
            <div className="space-y-3 border-t border-border pt-4">
              <Switch
                checked={byMemory}
                onChange={setByMemory}
                label="Also scale on memory"
                description="The busier of CPU and memory decides."
              />
              {byMemory ? (
                <Field label="Memory target (%)" className="max-w-[180px]">
                  {(p) => (
                    <Stepper {...p} min={10} max={95} step={5} suffix="%" value={targetMemory} onChange={setTargetMemory} />
                  )}
                </Field>
              ) : null}
            </div>
          </div>
        ) : turningOff ? null : (
          <div className="py-2">
            <ReplicaPicker value={n} onChange={setN} />
          </div>
        )}
        <RoomNote text={roomNote} />
        <p className="rounded-lg bg-muted/50 px-3 py-2.5 text-[12.5px] text-muted-foreground">
          {autoscaling ? (
            invalid ? (
              "At least 1 replica, max above min, targets 10% to 95%."
            ) : (
              <>
                Replicas are added when average CPU use goes above {targetCpu}%
                of the {cpu(app.resources.cpuRequest)} each one requests, and
                removed once it stays below for 5 minutes. Now{" "}
                {app.runtime.readyReplicas} of {live} ready.
              </>
            )
          ) : turningOff ? (
            `It stays at ${app.runtime.readyReplicas || 1} until you change it.`
          ) : (
            <>
              Now{" "}
              {stopped
                ? "stopped"
                : `${app.runtime.readyReplicas} of ${app.replicas} ready`}
              . Each replica gets up to {perPod}
              {n > 1 && app.domains.length
                ? ", and traffic is shared between them"
                : ""}
              .
              {app.workloadKind === "StatefulSet" || app.kind === "service"
                ? " Databases and other services with a volume usually run as one replica."
                : ""}
            </>
          )}
        </p>
      </div>
    </Dialog>
  );
}
