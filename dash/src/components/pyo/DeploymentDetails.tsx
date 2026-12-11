import { Layered } from "~/components/ui/Layered";
import {
  AppWindowIcon,
  ArrowClockwiseIcon,
  BracketsCurlyIcon,
  ClockIcon,
  CpuIcon,
  GitCommitIcon,
  HashIcon,
  InfoIcon,
  ListBulletsIcon,
  ScrollIcon,
  StackIcon,
  ArrowCounterClockwiseIcon,
  ArrowUpRightIcon,
  CaretRightIcon,
  CheckCircleIcon,
  CheckIcon,
  CircleNotchIcon,
  CopyIcon,
  DotsThreeIcon,
  RocketLaunchIcon,
  StopCircleIcon,
  StopIcon,
  WarningCircleIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { Celebration } from "~/components/pyo/Celebration";
import { copyIdItem } from "~/components/pyo/copyId";
import { Link, useNavigate } from "@tanstack/react-router";
import { AppLink } from "~/components/ui/AppLink";
import { useEffect, useMemo, useState, type ReactNode } from "react";
import {
  DeployActor,
  TRIGGER_LABEL,
  useDeploymentActions,
} from "~/components/pyo/DeploymentsTable";
import { imageRefLabel, SourceMark } from "~/components/pyo/ProjectCard";
import { UploadText } from "~/components/pyo/common";
import {
  LogLines,
  WrapSwitch,
  copyLines,
  useWrapLines,
} from "~/components/pyo/LogViewer";
import { stripAnsi } from "~/lib/pyo/ansi";
import { ZoomButton, Zoomable } from "~/components/ui/Zoom";
import { Button, ButtonLink, buttonClass } from "~/components/ui/Button";
import { Menu } from "~/components/ui/Menu";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { EmptyState, Page } from "~/components/ui/Panel";
import { DetailRow, Group, GroupedPage } from "~/components/ui/Grouped";
import { StatusNote, type NoteTone } from "~/components/ui/StatusNote";
import { CopyButton, SearchInput } from "~/components/ui/Table";
import {
  clock,
  cpu,
  domainUrl,
  duration,
  fullImageRef,
  mem,
  timeAgo,
} from "~/lib/pyo/format";
import { currentSlug, teamPath } from "~/lib/pyo/paths";
import { deploymentSteps, type DeploymentStep } from "~/lib/pyo/deploymentSteps";
import { isActive, STAGE_LABEL } from "~/lib/pyo/simulation";
import {
  activeDeploymentFor,
  api,
  deploymentPath,
  usePyo,
  serviceParams,
  servicePath,
} from "~/lib/pyo/store";
import type { Deployment, DeploymentStage, LogEntry } from "~/lib/pyo/types";
import { buildFileOf } from "~/lib/pyo/detect";
import { lanUrl } from "~/lib/pyo/freeDomain";

// One question first: did it work? Then what was deployed, the next thing to
// do, and the logs. Everything else is under "More details".

/** Re-render every second while something is running, for elapsed time. */
function useNow(active: boolean) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [active]);
  return now;
}

/**
 * One deployment's details. `inService`: shown in its service's Deployments
 * tab, under the service's header. Otherwise a page of its own, for a
 * deployment whose service was deleted.
 */
export function DeploymentDetails({
  deploymentId,
  inService = false,
}: {
  deploymentId: string;
  inService?: boolean;
}) {
  const s = usePyo();
  const navigate = useNavigate();
  const d = s.deployments.find((x) => x.id === deploymentId);
  const actions = useDeploymentActions(s);
  const now = useNow(!!d && isActive(d.status));

  if (!d)
    return inService ? (
      <EmptyState
        icon={RocketLaunchIcon}
        title="Deployment not found"
        description="It may be too old to show."
      />
    ) : (
      <Page>
        <EmptyState
          icon={RocketLaunchIcon}
          title="Deployment not found"
          description="It may belong to a deleted service."
          action={
            <ButtonLink href="/projects" size="sm" variant="secondary">
              Projects
            </ButtonLink>
          }
        />
      </Page>
    );

  const app = s.services.find((a) => a.id === d.serviceId);
  const active = isActive(d.status);
  const busy = app ? !!activeDeploymentFor(s, app.id) : true;
  const current = app?.currentDeploymentId === d.id;
  const domain = app?.domains.find((x) => x.status === "active");
  // No domain: its port on the server, on the local network.
  const lan = app && !domain ? lanUrl(s, app) : undefined;
  const url = domain ? domainUrl(domain) : lan;
  const live = s.deployments.find((x) => x.id === app?.currentDeploymentId);
  const olderStillLive =
    !!live && live.id !== d.id && live.createdAt < d.createdAt;
  const failed = d.status === "failed";
  const elapsed = (d.finishedAt ?? now) - d.createdAt;

  const go = (id: string) =>
    void navigate({ href: teamPath(currentSlug(), deploymentPath(id)) });
  // "Try again" uses the app's current settings, so a fix made after the
  // failure (a port, a variable) is picked up.
  const retry = () => app && go(api.deploy(app.id, { trigger: "retry" }));
  const redeploy = () => app && go(api.deploy(app.id, { trigger: "redeploy" }));

  // A failure the settings can fix: where to fix it, beside "Try again".
  const fix =
    failed && app ? FIX[d.failure?.reason ?? ""] : undefined;

  // The one obvious next step.
  const primary = active ? (
    <Button variant="secondary" size="sm" onClick={() => actions.cancel(d)}>
      <StopIcon size={13} /> Cancel
    </Button>
  ) : failed || d.status === "cancelled" ? (
    <>
      {fix && app ? (
        <ButtonLink
          href={servicePath(app.id, fix.tab)}
          size="sm"
          variant="secondary"
        >
          {fix.label}
        </ButtonLink>
      ) : null}
      <Button size="sm" disabled={busy || !app} onClick={retry}>
        <ArrowClockwiseIcon size={13} /> Try again
      </Button>
    </>
  ) : current && url ? (
    <a
      href={url}
      target="_blank"
      rel="noreferrer"
      className={buttonClass("primary", "sm")}
    >
      Visit <ArrowUpRightIcon size={12} weight="bold" />
    </a>
  ) : current && app && d.status === "succeeded" && app.ports.length ? (
    <ButtonLink href={servicePath(app.id, "domains")} size="sm">
      Add a domain
    </ButtonLink>
  ) : null;

  // Where it came from, and who started it. One row from sm up, where a
  // long source truncates. Phones put the trigger on its own line.
  const line = (
    <span className="flex flex-col items-start gap-y-0.5 text-[12.5px] text-muted-foreground sm:flex-row sm:items-center sm:gap-x-2">
      <Source d={d} />
      <Badge>
        {TRIGGER_LABEL[d.trigger]} by <DeployActor name={d.actor} size={14} />{" "}
        {timeAgo(d.createdAt)}
      </Badge>
    </span>
  );
  const actionsBar = (
    <>
      {primary}
      <Menu
        label="More actions"
        items={[
          ...(app && !active && !failed && d.status !== "cancelled"
            ? [
                {
                  label: "Redeploy",
                  icon: <ArrowClockwiseIcon size={14} />,
                  disabled: busy,
                  onSelect: redeploy,
                },
              ]
            : []),
          ...(d.status === "succeeded" && !current && app
            ? [
                {
                  label: "Roll back to this version",
                  icon: <ArrowCounterClockwiseIcon size={14} />,
                  disabled: busy,
                  onSelect: () => actions.rollback(d),
                },
              ]
            : []),
          ...(app && !inService
            ? [
                {
                  label: "Open service",
                  icon: <AppWindowIcon size={14} />,
                  href: servicePath(app.id),
                },
              ]
            : []),
          {
            label: "Copy logs",
            icon: <CopyIcon size={14} />,
            disabled: !d.logs.length,
            onSelect: () => copyLines(d.logs),
          },
          copyIdItem("Deployment", d.id),
          ...(app ? [copyIdItem("Service", app.id)] : []),
        ]}
        trigger={(t) => (
          <Button
            {...t}
            variant="secondary"
            size="icon"
            aria-label="More actions"
          >
            <DotsThreeIcon size={16} weight="bold" />
          </Button>
        )}
      />
    </>
  );

  const body = (
    <>
      {/* In the service, its own header names it: just the line and the actions. */}
      {inService ? (
        <div className="flex flex-wrap items-center justify-between gap-3">
          <div className="min-w-0">{line}</div>
          <div className="flex items-center gap-2">{actionsBar}</div>
        </div>
      ) : null}

      {app &&
      current &&
      d.status === "succeeded" &&
      d.trigger !== "rollback" &&
      d.finishedAt &&
      Date.now() - d.finishedAt < 30 * 60_000 &&
      !s.deployments.some(
        (x) =>
          x.serviceId === d.serviceId &&
          x.id !== d.id &&
          x.status === "succeeded" &&
          x.createdAt < d.createdAt,
      ) ? (
        <Celebration
          name={app.name}
          took={duration(elapsed)}
          url={url}
          servicePath={servicePath(app.id)}
        />
      ) : null}

      <StatusCard
        d={d}
        serviceName={app?.name ?? "The service"}
        current={current}
        domain={domain?.hostname}
        lan={lan}
        olderStillLive={olderStillLive}
        elapsed={elapsed}
      />

      {d.warnings?.length ? (
        <StatusNote
          tone="warning"
          icon={<WarningIcon size={15} />}
          title="Check the image"
          label="Warning"
        >
          {d.warnings.join(" ")}
        </StatusNote>
      ) : null}

      <Steps d={d} now={now} />

      <MoreDetails d={d} />
      {actions.dialogs}
    </>
  );
  return inService ? (
    <div className="space-y-7">{body}</div>
  ) : (
    <GroupedPage
      wide
      title={
        app ? (
          <Link
            to="/$team/$projectId/$serviceId"
            params={{ team: currentSlug(), ...serviceParams(app.id) }}
            className="hover:text-primary"
          >
            {app.name}
          </Link>
        ) : (
          "Deleted service"
        )
      }
      subtitle={line}
      actions={actionsBar}
    >
      {body}
    </GroupedPage>
  );
}

/** Failures the service's settings can fix, and the tab that has them. */
const FIX: Record<string, { label: string; tab: string }> = {
  HealthCheckFailing: { label: "Edit health check", tab: "resources" },
  OOMKilled: { label: "Edit resources", tab: "resources" },
  Unschedulable: { label: "Edit resources", tab: "resources" },
};

/** What the builder built from: the language and "zero config" for Railpack, or the build file. */
function BuildChips({ language, railpack }: { language: string; railpack: boolean }) {
  const chip = "shrink-0 whitespace-nowrap rounded-md bg-muted px-1.5 py-px text-[11.5px]";
  return railpack ? (
    <>
      <span className={chip}>{language}</span>
      <span className={chip}>zero config</span>
    </>
  ) : (
    <span className={chip}>{buildFileOf(language)}</span>
  );
}

function Source({ d }: { d: Deployment }) {
  const src = d.source;
  if (src.type === "git") {
    const repo = src.repoUrl
      .replace(/^https?:\/\/(www\.)?/, "")
      .replace(/\.git$/, "");
    return (
      <span className="inline-flex min-w-0 max-w-full items-center gap-1.5">
        <SourceMark source={src} />
        <span className="truncate">{repo}</span>
        <span className="shrink-0 whitespace-nowrap text-foreground">
          {src.branch}
        </span>
        {d.revisionLabel ? (
          <span className="shrink-0 font-mono text-[12px]">
            {d.revisionLabel}
          </span>
        ) : null}
        {/* How the builder built it: the repo's Dockerfile or Containerfile, or what Railpack detected. */}
        {src.buildpackLanguage ? (
          <span
            className="inline-flex shrink-0 items-center gap-1.5"
            title={
              src.builder === "railpack"
                ? "No Dockerfile, so Railpack detected how to build it"
                : `Built with the repository's ${buildFileOf(src.buildpackLanguage)}`
            }
          >
            <BuildChips language={src.buildpackLanguage} railpack={src.builder === "railpack"} />
          </span>
        ) : null}
      </span>
    );
  }
  if (src.type === "upload") {
    return (
      <span className="inline-flex min-w-0 max-w-full items-center gap-1.5">
        <SourceMark source={src} />
        <UploadText source={src} />
        {d.revisionLabel ? (
          <span className="shrink-0 font-mono text-[12px]">
            {d.revisionLabel}
          </span>
        ) : null}
        {src.buildpackLanguage ? (
          <BuildChips language={src.buildpackLanguage} railpack={src.builder === "railpack"} />
        ) : null}
      </span>
    );
  }
  return (
    <span className="inline-flex min-w-0 max-w-full items-center gap-1.5">
      <SourceMark source={src} />
      <span
        className="truncate font-mono text-[12.5px] text-foreground"
        title={fullImageRef(src.image, src.reference)}
      >
        {imageRefLabel(src.image, src.reference)}
      </span>
      {src.image ? (
        <CopyButton
          value={fullImageRef(src.image, src.reference)}
          label="Copy image"
          className="-my-1"
        />
      ) : null}
    </span>
  );
}

/**
 * The outcome as one card: a tinted icon, a short title and one sentence.
 * Everything else lives in the logs and "More details".
 */
function StatusCard({
  d,
  serviceName,
  current,
  domain,
  lan,
  olderStillLive,
  elapsed,
}: {
  d: Deployment;
  serviceName: string;
  current: boolean;
  domain?: string;
  /** Where it opens on the local network, without a domain. */
  lan?: string;
  olderStillLive: boolean;
  elapsed: number;
}) {
  const took = duration(elapsed);
  let tone: NoteTone;
  let icon: ReactNode;
  let title: string;
  let body: ReactNode;

  if (d.status === "rolling_back") {
    tone = "progress";
    icon = <CircleNotchIcon size={15} className="animate-spin" />;
    title = "Rolling back…";
    body = (
      <LabelRow>
        {`${d.failure?.message ? `${d.failure.message} ` : ""}Putting the previous version back`}
        <Badge>{took} so far</Badge>
      </LabelRow>
    );
  } else if (isActive(d.status)) {
    const steps = deploymentSteps(d);
    const at = Math.max(0, steps.findIndex((x) => x.state === "running"));
    tone = "progress";
    icon = <CircleNotchIcon size={15} className="animate-spin" />;
    title = `${STAGE_LABEL[d.status as DeploymentStage]}…`;
    body = (
      <LabelRow>
        {steps[at]?.label ?? "Deploying"}
        <Badge>{took} so far</Badge>
      </LabelRow>
    );
  } else if (d.status === "succeeded" && current) {
    tone = "success";
    icon = <CheckCircleIcon size={15} />;
    title = d.trigger === "rollback" ? "Rolled back" : "Deployed";
    body = domain ? (
      <>
        {serviceName} is live at{" "}
        <a
          href={`http://${domain}`}
          target="_blank"
          rel="noreferrer"
          className="text-foreground hover:text-primary"
        >
          {domain}
        </a>
        . Took {took}.
      </>
    ) : lan ? (
      <>
        {serviceName} is live on your network at{" "}
        <a
          href={lan}
          target="_blank"
          rel="noreferrer"
          className="text-foreground hover:text-primary"
        >
          {lan.replace(/^http:\/\//, "")}
        </a>
        . Took {took}.{" "}
        <Link
          to="/$team/integrations"
          params={{ team: currentSlug() }}
          hash="tailscale"
          className="font-medium text-foreground hover:text-primary"
        >
          Set up Tailscale for HTTPS
        </Link>
      </>
    ) : (
      `${serviceName} is live inside the cluster. Took ${took}.`
    );
  } else if (d.status === "succeeded") {
    tone = "neutral";
    icon = <CheckCircleIcon size={15} />;
    title = "Replaced";
    body = "This version deployed fine. A newer deployment is live now.";
  } else if (d.status === "failed") {
    tone = "danger";
    icon = <WarningCircleIcon size={15} />;
    title = d.autoRolledBack
      ? "Deployment failed, rolled back"
      : "Deployment failed";
    const after =
      d.autoRolledBack === true
        ? " The previous version is back."
        : d.autoRolledBack === false
          ? " Putting the previous version back didn't work either. Check the service's logs."
          : olderStillLive
            ? " Your previous version is still live."
            : "";
    body = `${d.failure?.message ?? "The rollout didn't finish."}${after}`;
  } else {
    tone = "neutral";
    icon = <StopCircleIcon size={15} />;
    title = "Cancelled";
    body = `Stopped after ${took}.${d.autoRolledBack ? " The previous version was put back." : olderStillLive ? " Your previous version is still live." : ""}`;
  }

  return (
    <StatusNote tone={tone} icon={icon} title={title}>
      {body}
    </StatusNote>
  );
}

/**
 * The rollout, step by step: how each went, how long it took and what it
 * logged. The step it's at is open, and so is one that failed. A finished
 * deployment opens its first step with lines.
 */
function Steps({ d, now }: { d: Deployment; now: number }) {
  const [query, setQuery] = useState("");
  const [zoomed, setZoomed] = useState(false);
  const [wrap, setWrap] = useWrapLines();
  /** Steps opened or closed by hand. */
  const [picked, setPicked] = useState<Record<number, boolean>>({});
  const steps = useMemo(
    () => deploymentSteps(d),
    [d.status, d.stages, d.logs, d.failure, d.finishedAt],
  );
  const q = query.toLowerCase();
  const matching = (logs: LogEntry[]) =>
    q ? logs.filter((l) => stripAnsi(l.message).toLowerCase().includes(q)) : logs;
  const shown = matching(d.logs);
  const busy = steps.some((x) => x.state === "running" || x.state === "failed" || x.state === "stopped");
  const firstWithLines = steps.findIndex((x) => x.logs.length);
  const isOpen = (x: DeploymentStep, i: number) =>
    q
      ? matching(x.logs).length > 0
      : (picked[i] ??
        (busy ? x.state === "running" || x.state === "failed" || x.state === "stopped" : i === firstWithLines));
  return (
    <Layered bare title={<><ScrollIcon size={14} weight="fill" /> Steps and logs</>}>
      <section
        aria-label="Steps and logs"
        className="overflow-hidden rounded-xl border border-frame-border bg-muted"
      >
        <Zoomable
          zoomed={zoomed}
          onClose={() => setZoomed(false)}
          label="Deployment logs"
        >
          <div className={zoomed ? "flex min-h-0 flex-1 flex-col" : ""}>
            <div className="flex flex-wrap items-center gap-3 border-b border-divider px-4 py-2.5">
              {zoomed ? <h2 className="text-[14px] font-medium">Steps and logs</h2> : null}
              <SearchInput
                value={query}
                onChange={setQuery}
                placeholder="Search"
                className="ml-auto w-full sm:w-56"
              />
              <Button
                variant="ghost"
                size="xs"
                disabled={!shown.length}
                onClick={() => copyLines(shown)}
              >
                <CopyIcon size={12} /> Copy
              </Button>
              <ZoomButton
                zoomed={zoomed}
                onClick={() => setZoomed((z) => !z)}
              />
            </div>
            {steps.length ? (
              // The steps down one line, each with its mark on it and
              // its log lines in a box of their own beside it.
              <ol className={`px-4 pt-4 ${zoomed ? "min-h-0 flex-1 overflow-y-auto" : ""}`}>
                {steps.map((x, i) => {
                  const lines = matching(x.logs);
                  const open = isOpen(x, i);
                  const can = x.state !== "waiting";
                  const took =
                    x.startedAt == null
                      ? ""
                      : duration((x.finishedAt ?? (x.state === "running" ? now : x.startedAt)) - x.startedAt);
                  return (
                    <li key={x.label} className="relative flex gap-3 pb-4">
                      {i < steps.length - 1 ? (
                        <span
                          aria-hidden
                          className="absolute bottom-1 left-[9px] top-6 w-0.5 rounded-full bg-border"
                        />
                      ) : null}
                      <StepMark state={x.state} />
                      <div className="min-w-0 flex-1">
                        <button
                          type="button"
                          disabled={!can}
                          aria-expanded={can ? open : undefined}
                          onClick={() => setPicked((p) => ({ ...p, [i]: !open }))}
                          className={`group flex min-h-5 w-full items-center gap-3 text-left text-[13px] ${can ? "" : "cursor-default"}`}
                        >
                          <span className="min-w-0 flex-1">
                            <LabelRow>
                              <span
                                className={`font-medium ${x.state === "waiting" ? "text-muted-foreground" : "group-hover:text-primary"}`}
                              >
                                {x.label}
                              </span>
                              {x.stage ? <Badge>{STAGE_LABEL[x.stage]}</Badge> : null}
                              {x.state === "failed" ? <Badge tone="danger">Failed</Badge> : null}
                              {x.state === "stopped" ? <Badge>Stopped</Badge> : null}
                            </LabelRow>
                          </span>
                          {took ? (
                            <span className="shrink-0 text-[12px] tabular-nums text-muted-foreground">{took}</span>
                          ) : null}
                          {can ? (
                            <CaretRightIcon
                              size={12}
                              className={`shrink-0 text-muted-foreground transition-transform ${open ? "rotate-90" : ""}`}
                            />
                          ) : null}
                        </button>
                        {can && open ? (
                          <div className="mt-2.5 overflow-hidden rounded-xl border border-frame-border bg-canvas">
                            <LogLines
                              entries={lines}
                              query={query}
                              wrap={wrap}
                              height={zoomed ? "" : "max-h-[360px]"}
                              empty={
                                query
                                  ? "No lines match."
                                  : x.state === "running"
                                    ? "Waiting for the first log line…"
                                    : "This step logged nothing."
                              }
                            />
                          </div>
                        ) : null}
                      </div>
                    </li>
                  );
                })}
              </ol>
            ) : (
              // An old record with no stages: its lines, as one list.
              <LogLines
                entries={shown}
                query={query}
                wrap={wrap}
                height={zoomed ? "min-h-0 flex-1" : undefined}
                empty={query ? "No lines match." : "Waiting for the first log line…"}
              />
            )}
            <div className="hidden justify-end border-t border-divider px-4 py-1.5 sm:flex">
              <WrapSwitch wrap={wrap} onChange={setWrap} />
            </div>
          </div>
        </Zoomable>
      </section>
    </Layered>
  );
}

/** How a step went, as its mark. */
function StepMark({ state }: { state: DeploymentStep["state"] }) {
  if (state === "done")
    return (
      <span className="flex size-5 shrink-0 items-center justify-center rounded-full bg-success text-background">
        <CheckIcon size={11} weight="bold" />
      </span>
    );
  if (state === "running")
    return <CircleNotchIcon size={20} className="shrink-0 animate-spin text-primary" />;
  if (state === "failed")
    return <WarningCircleIcon size={20} weight="fill" className="shrink-0 text-destructive" />;
  if (state === "stopped")
    return <StopCircleIcon size={20} className="shrink-0 text-muted-foreground" />;
  return <span className="size-5 shrink-0 rounded-full border-2 border-border-strong" />;
}

/** Everything that's useful sometimes: IDs, timing, events, configuration. */
function MoreDetails({ d }: { d: Deployment }) {
  const [open, setOpen] = useState(false);
  const warnings = d.events.filter((e) => e.type === "Warning").length;
  return (
    <Layered bare title={<><InfoIcon size={14} weight="fill" /> Details</>}>
      <div className="space-y-2">
        <Group>
          <button
            type="button"
            onClick={() => setOpen((o) => !o)}
            aria-expanded={open}
            className="flex min-h-10 w-full items-center gap-2.5 px-3.5 py-2 text-left text-[13px] font-medium transition-colors hover:bg-accent/60"
          >
            <CaretRightIcon
              size={12}
              className={`text-muted-foreground transition-transform ${open ? "rotate-90" : ""}`}
            />
            {open ? "Hide details" : "Show details"}
            {warnings ? (
              <span className="ml-auto text-[12px] font-normal text-warning">
                {warnings} warning{warnings === 1 ? "" : "s"}
              </span>
            ) : null}
          </button>
          {open ? (
            <>
              <DetailRow icon={HashIcon} label="Deployment ID">
                <span className="truncate font-mono text-[12px]">{d.id}</span>
                <CopyButton value={d.id} label="Copy ID" className="-my-1" />
              </DetailRow>
              <DetailRow icon={ClockIcon} label="Started">
                {clock(d.createdAt)}
              </DetailRow>
              <DetailRow icon={StackIcon} label="Replicas">
                {d.config.replicas}
              </DetailRow>
              <DetailRow icon={CpuIcon} label="Resources">
                {cpu(d.config.resources.cpuRequest)} CPU
                <Badge>{mem(d.config.resources.memoryRequest)}</Badge>
              </DetailRow>
              <DetailRow icon={BracketsCurlyIcon} label="Environment">
                {d.config.envKeys.length ? (
                  <span className="truncate font-mono text-[12px]" title={d.config.envKeys.join(", ")}>
                    {d.config.envKeys.join(", ")}
                  </span>
                ) : (
                  <span className="text-muted-foreground">No variables</span>
                )}
              </DetailRow>
              {d.revision && d.source.type === "git" ? (
                <DetailRow icon={GitCommitIcon} label="Commit">
                  <span className="truncate font-mono text-[12px]">{d.revision}</span>
                </DetailRow>
              ) : null}
              {d.rollbackOf ? (
                <DetailRow icon={ArrowCounterClockwiseIcon} label="Rolled back to">
                  <DeploymentLink id={d.rollbackOf} />
                </DetailRow>
              ) : null}
              {d.retryOf ? (
                <DetailRow icon={ArrowClockwiseIcon} label="Retry of">
                  <DeploymentLink id={d.retryOf} />
                </DetailRow>
              ) : null}
            </>
          ) : null}
        </Group>
        {open ? (
          <Group>
            {d.events.length ? (
              d.events.map((e, i) => (
                <div key={i} className="flex gap-3 px-3.5 py-2 text-[12.5px]">
                  <span className="w-16 shrink-0 pt-px font-mono text-[11.5px] text-muted-foreground">
                    {clock(e.at)}
                  </span>
                  <span className="min-w-0">
                    <span className={`font-medium ${e.type === "Warning" ? "text-warning" : ""}`}>
                      {e.reason}
                    </span>{" "}
                    <span className="text-muted-foreground">{e.message}</span>
                  </span>
                </div>
              ))
            ) : (
              <DetailRow icon={ListBulletsIcon} label="Events">
                <span className="text-muted-foreground">None yet</span>
              </DetailRow>
            )}
          </Group>
        ) : null}
      </div>
    </Layered>
  );
}

function DeploymentLink({ id }: { id: string }) {
  return (
    <AppLink
      href={deploymentPath(id)}
      className="font-mono text-[12px] hover:text-primary"
    >
      {id}
    </AppLink>
  );
}
