import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import {
  AvailabilityField,
  ResourceSummary,
  SIZE_SPECS,
  SizeFields,
  customError,
  instancesOf,
  maxReadReplicas,
  replicasValid,
  SIZES,
} from "~/components/pyo/Databases";
import { LearnMore } from "~/components/ui/LearnMore";
import { CopyButton } from "~/components/ui/Table";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import {
  ArrowsMergeIcon,
  CopySimpleIcon,
  CpuIcon,
  GlobeSimpleIcon,
  HardDriveIcon,
  RobotIcon,
  ShieldCheckIcon,
  TrashIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { Input, Stepper, Switch } from "~/components/ui/Field";
import { Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { currentSlug, teamPath } from "~/lib/pyo/paths";
import { DB_SECTION, api } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Database } from "~/lib/pyo/types";
import { useDatabase } from "./DatabaseLayout";

export function DatabaseSettings() {
  const d = useDatabase();
  return d ? <Settings key={d.id} d={d} /> : null;
}

function Settings({ d }: { d: Database }) {
  const navigate = useNavigate();
  const [size, setSize] = useState<string>(d.size);
  const [cpu, setCpu] = useState(d.cpuMillis ?? SIZE_SPECS[d.size]?.cpu ?? 500);
  const [mem, setMem] = useState(d.memoryMi ?? SIZE_SPECS[d.size]?.mem ?? 1024);
  const custom = size === "custom";
  const sizeError = custom ? customError(d.engine, cpu, mem) : "";
  const [ha, setHa] = useState(d.instances > 1);
  const [replicas, setReplicas] = useState(
    d.instances > 1 ? d.instances - 1 : 2,
  );
  const instances = instancesOf(ha, replicas);
  const [storage, setStorage] = useState(d.storageGi);
  const [pooler, setPooler] = useState(d.pooler);
  const [rest, setRest] = useState(d.rest);
  const [saving, setSaving] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const dirty =
    size !== d.size ||
    (custom && (cpu !== d.cpuMillis || mem !== d.memoryMi)) ||
    instances !== d.instances ||
    storage !== d.storageGi ||
    pooler !== d.pooler ||
    rest !== d.rest;
  const storageError =
    storage < d.storageGi
      ? `Storage only grows: ${d.storageGi} GiB now.`
      : storage > 1000
        ? "At most 1000 GiB."
        : "";
  const save = async () => {
    setSaving(true);
    const r = await api.updateDatabase(d.id, {
      size,
      ...(custom ? { cpuMillis: cpu, memoryMi: mem } : {}),
      instances,
      storageGi: storage,
      ...(d.engine === "postgres"
        ? { pooler }
        : d.engine === "valkey"
          ? { rest }
          : {}),
    });
    setSaving(false);
    if ("error" in r)
      toast({ tone: "error", title: "Not saved", description: r.error });
    else
      toast({
        title: "Saved",
        description: d.connections.length
          ? "Connected services get changes on their next deploy."
          : undefined,
      });
  };
  const discard = () => {
    setSize(d.size);
    setCpu(d.cpuMillis ?? SIZE_SPECS[d.size]?.cpu ?? 500);
    setMem(d.memoryMi ?? SIZE_SPECS[d.size]?.mem ?? 1024);
    setHa(d.instances > 1);
    setReplicas(d.instances > 1 ? d.instances - 1 : 2);
    setStorage(d.storageGi);
    setPooler(d.pooler);
    setRest(d.rest);
  };
  return (
    // Wide screens: the settings, and beside them how to change the same
    // settings through an AI agent. Narrower: the agent part goes below.
    <div className="grid items-start gap-7 xl:grid-cols-[minmax(0,680px)_minmax(0,1fr)]">
      <div className="min-w-0 space-y-7">
        <Section label="Resources" icon={CpuIcon}>
          <Group>
            <div className="space-y-5 px-3.5 py-3.5">
              <AvailabilityField
                engine={d.engine}
                ha={ha}
                replicas={replicas}
                atLeast={d.engine === "mysql" ? d.instances : 1}
                onChange={(h, r) => {
                  setHa(h);
                  setReplicas(r);
                }}
              />
              <SizeFields
                engine={d.engine}
                size={size}
                cpu={cpu}
                mem={mem}
                onChange={(v) => {
                  setSize(v.size);
                  setCpu(v.cpu);
                  setMem(v.mem);
                }}
              />
            </div>
            <Row
              icon={HardDriveIcon}
              title="Storage (GiB)"
              subtitle={
                storageError ? <span className="text-destructive">{storageError}</span> : "Per instance. Only grows."
              }
              right={
                <Input
                  aria-label="Storage in GiB"
                  type="number"
                  min={d.storageGi}
                  max={1000}
                  className="!h-8 w-24 !text-[12.5px]"
                  value={storage}
                  onChange={(e) => setStorage(Number(e.target.value))}
                />
              }
            />
            {d.engine === "postgres" ? (
              <Row
                icon={ArrowsMergeIcon}
                title="Connection pooler"
                subtitle="Many service connections share a few database connections."
                right={<Switch ariaLabel="Connection pooler" checked={pooler} onChange={setPooler} />}
              />
            ) : d.engine === "valkey" ? (
              <Row
                icon={GlobeSimpleIcon}
                title="REST API"
                subtitle="For serverless and edge code."
                right={<Switch ariaLabel="REST API" checked={rest} onChange={setRest} />}
              />
            ) : null}
            <div className="px-3.5 py-3">
              <ResourceSummary
                engine={d.engine}
                cpu={custom ? cpu : (SIZE_SPECS[size]?.cpu ?? 0)}
                mem={custom ? mem : (SIZE_SPECS[size]?.mem ?? 0)}
                storageGi={storage}
                instances={instances}
                readReplicas={d.readReplicas?.instances ?? 0}
                pooler={pooler}
                rest={rest}
              />
            </div>
          </Group>
          {dirty ? (
            <SaveBar
              label={saving ? "Saving…" : "Save"}
              disabled={!!storageError || !!sizeError || !replicasValid(d.engine, ha, replicas) || saving}
              onDiscard={discard}
              onSave={() => void save()}
            />
          ) : null}
        </Section>
        {maxReadReplicas(d.engine) ? <ReadReplicas d={d} /> : null}
        <Section label="Danger zone" icon={WarningIcon} tone="danger">
          <Group>
            <Row
              icon={ShieldCheckIcon}
              title="Deletion protection"
              subtitle="While on, it can't be deleted."
              right={
                <Switch
                  ariaLabel="Deletion protection"
                  checked={d.deletionProtection}
                  onChange={async (v) => {
                    const r = await api.updateDatabase(d.id, { deletionProtection: v });
                    if ("error" in r) toast({ tone: "error", title: "Not saved", description: r.error });
                  }}
                />
              }
            />
            <Row
              icon={TrashIcon}
              title="Delete database"
              subtitle={
                d.deletionProtection
                  ? "Turn deletion protection off first."
                  : d.connections.length
                    ? "Disconnect its services first."
                    : "Its data is deleted."
              }
              right={
                <Button
                  variant="secondary"
                  size="sm"
                  className="text-destructive"
                  disabled={d.deletionProtection || d.connections.length > 0}
                  onClick={() => setDeleting(true)}
                >
                  Delete
                </Button>
              }
            />
          </Group>
        </Section>
        <ConfirmDialog
          open={deleting}
          onClose={() => setDeleting(false)}
          title={`Delete ${d.name}?`}
          description={`Deletes the database ${d.name} and its data. This can't be undone.`}
          confirmLabel="Delete database"
          onConfirm={async () => {
            const r = await api.deleteDatabase(d.id);
            if ("error" in r)
              return toast({
                tone: "error",
                title: "Not deleted",
                description: r.error,
              });
            toast({ title: `Deleting ${d.name}` });
            void navigate({
              href: teamPath(currentSlug(), `/${DB_SECTION[d.engine]}`),
            });
          }}
        />
      </div>
      <AgentPrompts d={d} />
    </div>
  );
}

/** Dedicated read replicas: their own pooler (Postgres) and a read URL. 0: none. */
function ReadReplicas({ d }: { d: Database }) {
  const max = maxReadReplicas(d.engine);
  const current = d.readReplicas?.instances ?? 0;
  const [count, setCount] = useState(current);
  const [saving, setSaving] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const pg = d.engine === "postgres";
  const save = async () => {
    setSaving(true);
    const r = await api.updateDatabase(d.id, { readReplicas: count });
    setSaving(false);
    if ("error" in r) toast({ tone: "error", title: "Not saved", description: r.error });
    // An API older than read replicas ignores the field and still says ok.
    else if (r.data.readReplicas !== count)
      toast({ tone: "error", title: "Not saved", description: "The running API doesn't support read replicas yet." })
    else
      toast({
        title: "Saved",
        description: d.connections.length ? "Connected services get changes on their next deploy." : undefined,
      });
  };
  return (
    <Section label="Read replicas" icon={CopySimpleIcon}>
      <Group>
        <Row
          icon={CopySimpleIcon}
          title="Read replicas"
          subtitle={
            pg
              ? "Serve reads only, through DATABASE_URL_READ, and never become the primary."
              : "Serve reads only, which REDIS_URL sends to them, and never become the primary."
          }
          right={
            <Stepper aria-label="Read replicas" min={0} max={max} value={count} onChange={setCount} className="w-[132px]" />
          }
        />
      </Group>
      {count !== current ? (
        <SaveBar
          label={saving ? "Saving…" : "Save"}
          disabled={saving}
          onDiscard={() => setCount(current)}
          onSave={() => (count === 0 && current > 0 ? setConfirming(true) : void save())}
        />
      ) : null}
      <ConfirmDialog
        open={confirming}
        onClose={() => setConfirming(false)}
        title="Remove the read replicas?"
        description={`Removes the read replicas of ${d.name}. ${pg ? "Connected services lose DATABASE_URL_READ on their next deploy." : "Reads go back to the primary."}`}
        confirmLabel="Remove read replicas"
        onConfirm={() => {
          setConfirming(false);
          void save();
        }}
      />
    </Section>
  );
}

/**
 * Example prompts that change this database's settings through an AI agent
 * connected to Pyo's MCP server (its update_database tool). Each says the
 * database's name, so the agent needs nothing else.
 */
function AgentPrompts({ d }: { d: Database }) {
  const next = SIZES[SIZES.findIndex((x) => x.value === d.size) + 1] ?? SIZES[1];
  const prompts = [
    `Resize ${d.name} to ${next.label}.`,
    d.instances > 1
      ? d.engine === "mysql"
        ? null
        : `Turn off high availability for ${d.name}.`
      : `Turn on high availability for ${d.name}.`,
    `Grow ${d.name}'s storage to ${d.storageGi * 2} GiB.`,
    maxReadReplicas(d.engine) ? `Add 1 read replica to ${d.name}.` : null,
  ].filter((p): p is string => !!p);
  return (
    <div className="xl:sticky xl:top-20">
      <Section label="With an AI agent" icon={RobotIcon}>
        <Group>
          <p className="px-3.5 py-3 text-[12.5px] text-muted-foreground">
            An agent connected to Pyo's MCP server can change these settings. For example:
          </p>
          {prompts.map((p) => (
            <div key={p} className="flex items-center gap-2 px-3.5 py-2.5">
              <span className="min-w-0 flex-1 text-[12.5px]">{p}</span>
              <CopyButton value={p} label="Copy prompt" />
            </div>
          ))}
          <div className="px-3.5 py-2.5">
            <LearnMore page="mcp" />
          </div>
        </Group>
      </Section>
    </div>
  );
}
