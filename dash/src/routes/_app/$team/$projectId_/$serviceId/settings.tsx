import {
  ArrowClockwiseIcon,
  ArrowCounterClockwiseIcon,
  CalendarIcon,
  CubeIcon,
  FileCodeIcon,
  FileIcon,
  GitBranchIcon,
  GitCommitIcon,
  HashIcon,
  LightningIcon,
  PackageIcon,
  StopIcon,
  TagIcon,
  TerminalIcon,
  TextAaIcon,
  TrashIcon,
  WarningIcon,
  WrenchIcon,
} from "@phosphor-icons/react";
import { AgentPrompts, servicePrompts } from "~/components/pyo/AgentPrompts";
import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { DeleteServiceDialog } from "~/components/pyo/VolumeDialogs";
import { servicePath } from "~/lib/pyo/store";
import { RESERVED_SERVICE_NAMES } from "~/lib/pyo/paths";
import { DeployHooksPanel } from "~/components/pyo/DeployHooks";
import { serviceSettingsNav, SettingsFrame } from "~/components/pyo/SettingsFrame";
import { useState, type ReactNode } from "react";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input, Switch } from "~/components/ui/Field";
import { Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { CopyButton } from "~/components/ui/Table";
import { BuildArgsEditor, type BuildArg } from "~/components/pyo/editors";
import { draftId } from "~/lib/pyo/draft";
import { DNS_LABEL, ENV_KEY } from "~/lib/pyo/format";
import { api, usePyo, projectParams, serviceIdOf } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Application, ServiceSource } from "~/lib/pyo/types";
import { currentSlug } from "~/lib/pyo/paths";

export const Route = createFileRoute("/_app/$team/$projectId_/$serviceId/settings")(
  {
    component: () => {
      const serviceId = serviceIdOf(Route.useParams());
      const app = usePyo().services.find((a) => a.id === serviceId);
      return app ? (
        <SettingsFrame items={serviceSettingsNav(app.id)}>
          <AppSettings key={app.id} app={app} />
        </SettingsFrame>
      ) : null;
    },
  },
);

/** A short field on the right of a row. */
const FIELD = "!h-8 w-56 !text-[12px]";

/** An error under a row's title, or its hint. */
const sub = (error: string | undefined, hint?: ReactNode) =>
  error ? <span className="text-destructive">{error}</span> : hint;

/** When a cron job runs, and what. Applied by the next deploy. */
function CronSettings({ app }: { app: Application }) {
  const [schedule, setSchedule] = useState(app.schedule ?? "");
  const [command, setCommand] = useState(app.command ?? "");
  const dirty =
    schedule !== (app.schedule ?? "") || command !== (app.command ?? "");
  const valid = schedule.trim().split(/\s+/).length === 5;
  return (
    <Section label="Schedule" icon={CalendarIcon}>
      <Group>
        <Row
          icon={CalendarIcon}
          title="Schedule"
          subtitle={sub(dirty && !valid ? "Use five fields, like 0 3 * * *." : undefined, "Cron syntax, in UTC.")}
          right={
            <Input
              aria-label="Schedule"
              mono
              className={FIELD}
              value={schedule}
              onChange={(e) => setSchedule(e.target.value)}
            />
          }
        />
        <Row
          icon={TerminalIcon}
          title="Command"
          subtitle="Runs the image's default if empty."
          right={
            <Input
              aria-label="Command"
              mono
              className={FIELD}
              value={command}
              onChange={(e) => setCommand(e.target.value)}
              placeholder="npm run cleanup"
            />
          }
        />
      </Group>
      {dirty ? (
        <SaveBar
          disabled={!valid}
          onDiscard={() => {
            setSchedule(app.schedule ?? "");
            setCommand(app.command ?? "");
          }}
          onSave={() => {
            api.updateService(
              app.id,
              { schedule: schedule.trim(), command: command.trim() },
              { requiresRedeploy: true },
            );
            toast({ title: "Saved", description: "Redeploy to roll it out." });
          }}
        />
      ) : null}
    </Section>
  );
}

function AppSettings({ app }: { app: Application }) {
  const s = usePyo();
  const navigate = useNavigate();
  const [name, setName] = useState(app.name);
  const [source, setSource] = useState<ServiceSource>(app.source);
  const savedArgs =
    app.source.type === "git" || app.source.type === "upload"
      ? app.source.buildArgs
      : [];
  const initialArgs = () => (savedArgs ?? []).map((a) => ({ id: draftId(), ...a }));
  const [buildArgs, setBuildArgs] = useState<BuildArg[]>(initialArgs);
  const argList = buildArgs
    .filter((a) => a.key.trim())
    .map(({ key, value }) => ({ key: key.trim(), value }));
  const argErrors = Object.fromEntries(
    buildArgs
      .filter((a) => a.key.trim() && !ENV_KEY.test(a.key.trim()))
      .map((a) => [`buildArg.${a.id}`, "Use letters, digits and underscores."]),
  );
  const [confirm, setConfirm] = useState<"stop" | "restart" | "delete" | null>(
    null,
  );
  const taken = s.services.some(
    (a) => a.id !== app.id && a.projectId === app.projectId && a.name === name,
  );
  const nameError = !DNS_LABEL.test(name)
    ? "Lowercase letters, digits and dashes."
    : taken
      ? "Another service in this project uses this name."
      : name !== app.name && RESERVED_SERVICE_NAMES.includes(name)
        ? "A project page uses that name. Pick another."
        : "";
  const generalDirty = name !== app.name;
  const sourceDirty =
    JSON.stringify(source) !== JSON.stringify(app.source) ||
    JSON.stringify(argList) !== JSON.stringify(savedArgs ?? []);
  const cron = app.workloadKind === "CronJob";
  const connected =
    app.source.type === "git" && !!(app.source.installationId || app.source.gitConnectionId);
  const buildArgsRow = (
    <Row icon={WrenchIcon} title="Build arguments" subtitle="Used on the next deploy.">
      <BuildArgsEditor heading={false} value={buildArgs} onChange={setBuildArgs} errors={argErrors} />
    </Row>
  );

  return (
    <>
      <Section label="General" icon={CubeIcon}>
        <Group>
          <Row
            icon={TextAaIcon}
            title="Name"
            subtitle={sub(nameError, "Also its internal hostname, from the next deploy.")}
            right={
              <Input
                aria-label="Name"
                mono
                className={FIELD}
                value={name}
                onChange={(e) => setName(e.target.value.toLowerCase())}
              />
            }
          />
          <Row
            icon={HashIcon}
            title="Service ID"
            subtitle={<code className="font-mono text-[11.5px]">{app.id}</code>}
            right={<CopyButton value={app.id} label="Copy service ID" />}
          />
        </Group>
        {generalDirty ? (
          <SaveBar
            disabled={!!nameError}
            onDiscard={() => setName(app.name)}
            onSave={() => {
              api.updateService(
                app.id,
                { name },
                { requiresRedeploy: true, label: "general settings" },
              );
              toast({ title: "Settings saved" });
              // Its address follows its name.
              void navigate({
                href: `/${currentSlug()}${servicePath(app.id, "settings")}`,
                replace: true,
              });
            }}
          />
        ) : null}
      </Section>

      <Section label="Source" icon={PackageIcon}>
        <Group>
          {source.type === "upload" ? (
            <>
              <Row icon={FileIcon} title="A folder" subtitle="Deploy again with pyo deploy in the folder." />
              <Row
                icon={FileCodeIcon}
                title="Dockerfile"
                right={
                  <Input
                    aria-label="Dockerfile"
                    mono
                    className={FIELD}
                    value={source.dockerfilePath ?? "Dockerfile"}
                    onChange={(e) => setSource({ ...source, dockerfilePath: e.target.value })}
                  />
                }
              />
              {buildArgsRow}
            </>
          ) : source.type === "git" ? (
            <>
              <Row icon={GitBranchIcon} title="Repository">
                <Input
                  aria-label="Repository"
                  mono
                  className="!h-8 !text-[12px]"
                  value={source.repoUrl}
                  onChange={(e) => setSource({ ...source, repoUrl: e.target.value })}
                />
              </Row>
              <Row
                icon={GitCommitIcon}
                title="Branch"
                right={
                  <Input
                    aria-label="Branch"
                    mono
                    className={FIELD}
                    value={source.branch}
                    onChange={(e) => setSource({ ...source, branch: e.target.value })}
                  />
                }
              />
              {source.builder === "buildpacks" ? (
                <Row
                  icon={FileCodeIcon}
                  title="Build"
                  subtitle={
                    <LabelRow>
                      Buildpacks
                      {source.buildpackLanguage ? <Badge>{source.buildpackLanguage}</Badge> : null}
                    </LabelRow>
                  }
                />
              ) : (
                <Row
                  icon={FileCodeIcon}
                  title="Dockerfile"
                  right={
                    <Input
                      aria-label="Dockerfile"
                      mono
                      className={FIELD}
                      value={source.dockerfilePath}
                      onChange={(e) => setSource({ ...source, dockerfilePath: e.target.value })}
                    />
                  }
                />
              )}
              {buildArgsRow}
            </>
          ) : (
            <>
              <Row icon={PackageIcon} title="Image">
                <Input
                  aria-label="Image"
                  mono
                  className="!h-8 !text-[12px]"
                  value={source.image}
                  disabled={source.type === "template"}
                  onChange={(e) =>
                    source.type === "image" && setSource({ ...source, image: e.target.value })
                  }
                />
              </Row>
              <Row
                icon={TagIcon}
                title="Tag or digest"
                subtitle={
                  source.type === "template"
                    ? "Upgrading a stateful service can need a data migration."
                    : undefined
                }
                right={
                  <Input
                    aria-label="Tag or digest"
                    mono
                    className={FIELD}
                    value={source.reference}
                    onChange={(e) => setSource({ ...source, reference: e.target.value.trim() })}
                  />
                }
              />
            </>
          )}
        </Group>
        {sourceDirty ? (
          <SaveBar
            disabled={Object.keys(argErrors).length > 0}
            onDiscard={() => {
              setSource(app.source);
              setBuildArgs(initialArgs());
            }}
            onSave={() => {
              api.updateService(
                app.id,
                {
                  source:
                    source.type === "git" || source.type === "upload"
                      ? { ...source, buildArgs: argList }
                      : source,
                },
                { requiresRedeploy: true, label: "deployment source" },
              );
              toast({ title: "Source saved", description: "Redeploy to use it." });
            }}
          />
        ) : null}
      </Section>

      {cron ? <CronSettings app={app} /> : null}

      <Section label="Deploys" icon={LightningIcon}>
        <Group>
          {connected && app.source.type === "git" ? (
            <Row
              icon={GitBranchIcon}
              title={`Deploy every push to ${app.source.branch}`}
              subtitle="Paused while rolled back or pinned to a commit."
              right={
                <Switch
                  ariaLabel={`Deploy every push to ${app.source.branch}`}
                  checked={app.source.autoDeploy !== false}
                  onChange={(on) => {
                    if (app.source.type !== "git") return;
                    api.updateService(app.id, { source: { ...app.source, autoDeploy: on } });
                    toast({ title: on ? "Deploying on push" : "Not deploying on push" });
                  }}
                />
              }
            />
          ) : null}
          <Row
            icon={ArrowCounterClockwiseIcon}
            title="Roll back when a deploy fails"
            subtitle="Restores the live version."
            right={
              <Switch
                ariaLabel="Roll back when a deploy fails"
                checked={app.autoRollback !== false}
                onChange={(on) => {
                  api.updateService(app.id, { autoRollback: on });
                  toast({ title: on ? "Automatic rollback on" : "Automatic rollback off" });
                }}
              />
            }
          />
          {app.source.type === "git" && !cron ? (
            <Row
              icon={FileIcon}
              title="Serve as static files"
              subtitle="For static site builds. Off runs it as a service."
              right={
                <Switch
                  ariaLabel="Serve as static files"
                  checked={app.serveAs !== "service"}
                  onChange={(on) => {
                    api.updateService(
                      app.id,
                      { serveAs: on ? "static" : "service" },
                      { requiresRedeploy: true, label: "static files" },
                    );
                    toast({
                      title: on ? "Serve as static files" : "Run as a service",
                      description: "Redeploy to use it.",
                    });
                  }}
                />
              }
            />
          ) : null}
        </Group>
      </Section>

      <DeployHooksPanel projectId={app.projectId} serviceId={app.id} />

      <Section label="Danger zone" icon={WarningIcon} tone="danger">
        <Group>
          {[
            {
              k: "restart" as const,
              icon: ArrowClockwiseIcon,
              title: cron ? "Run now" : "Restart",
              body: cron ? "Start a run now, outside its schedule." : "One replica at a time.",
              disabled: app.status === "stopped",
            },
            {
              k: "stop" as const,
              icon: StopIcon,
              title: cron ? "Pause" : "Stop",
              body: cron
                ? "Stop its scheduled runs. Settings are kept."
                : "Scale to zero replicas. Data and settings are kept.",
              disabled: app.status === "stopped",
            },
            {
              k: "delete" as const,
              icon: TrashIcon,
              title: "Delete",
              body: "Remove the service and its history from Pyo.",
              disabled: false,
            },
          ].map((a) => (
            <Row
              key={a.k}
              icon={a.icon}
              title={a.title}
              subtitle={a.body}
              right={
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={a.disabled}
                  className={a.k === "delete" ? "text-destructive" : ""}
                  onClick={() => setConfirm(a.k)}
                >
                  {a.title}
                </Button>
              }
            />
          ))}
        </Group>
      </Section>
      <ConfirmDialog
        open={confirm === "restart"}
        onClose={() => setConfirm(null)}
        tone="primary"
        title={`Restart ${app.name}?`}
        description="One replica at a time."
        confirmLabel="Restart"
        onConfirm={() => api.restartService(app.id)}
      />
      <ConfirmDialog
        open={confirm === "stop"}
        onClose={() => setConfirm(null)}
        title={`Stop ${app.name}?`}
        description="Settings and data are kept."
        confirmLabel="Stop"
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
      <AgentPrompts prompts={servicePrompts(app.name)} />
    </>
  );
}
