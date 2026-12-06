import {
  ArchiveIcon,
  ArrowClockwiseIcon,
  CalendarCheckIcon,
  CheckCircleIcon,
  ClockCounterClockwiseIcon,
  ClockIcon,
  CloudIcon,
  DatabaseIcon,
  FolderIcon,
  GlobeIcon,
  HardDrivesIcon,
  type Icon,
  IdentificationCardIcon,
  InfoIcon,
  KeyIcon,
  LinkSimpleIcon,
  LockKeyIcon,
  LockSimpleIcon,
  PowerIcon,
  RepeatIcon,
  StackIcon,
  WarningCircleIcon,
} from "@phosphor-icons/react";
import { useState } from "react";
import { Badge, LabelRow, type Tone } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Field, Input, Segmented, Select, Switch } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { dateTime, timeAgo } from "~/lib/pyo/format";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { ControlBackupRun, ControlBackupSettings } from "~/lib/pyo/types";

// Backups of Pyo's own data (projects, services, settings, deployment
// history) to S3-compatible storage. Installation-wide, for its admin.

const PROVIDERS = [
  {
    id: "aws",
    label: "AWS S3",
    endpoint: "https://s3.us-east-1.amazonaws.com",
    region: "us-east-1",
  },
  {
    id: "r2",
    label: "Cloudflare R2",
    endpoint: "https://<account-id>.r2.cloudflarestorage.com",
    region: "auto",
  },
  {
    id: "b2",
    label: "Backblaze B2",
    endpoint: "https://s3.us-west-004.backblazeb2.com",
    region: "us-west-004",
  },
  {
    id: "minio",
    label: "MinIO / other",
    endpoint: "https://minio.example.com",
    region: "us-east-1",
  },
];

/** The bucket's plain fields, in the order they're asked. The secret key follows them. */
const S3_FIELDS: {
  key: "endpoint" | "bucket" | "region" | "prefix" | "accessKey";
  label: string;
  icon: Icon;
  placeholder?: string;
  /** Too long for the row's right side: it gets the full width. */
  wide?: boolean;
}[] = [
  {
    key: "endpoint",
    label: "Endpoint",
    icon: LinkSimpleIcon,
    placeholder: "https://s3.us-east-1.amazonaws.com",
    wide: true,
  },
  { key: "bucket", label: "Bucket", icon: ArchiveIcon, placeholder: "my-backups" },
  { key: "region", label: "Region", icon: GlobeIcon, placeholder: "us-east-1" },
  { key: "prefix", label: "Folder", icon: FolderIcon, placeholder: "pyo-backups" },
  { key: "accessKey", label: "Access key ID", icon: IdentificationCardIcon },
];

const SECRET_KEPT = "Saved, encrypted. Leave empty to keep it.";

/** A short field on a row's right side. */
const SHORT = "!h-8 w-56 !text-[12.5px]";

const STATUS: Record<
  ControlBackupRun["status"],
  { tone: Tone; label: string }
> = {
  queued: { tone: "neutral", label: "Queued" },
  running: { tone: "progress", label: "Backing up" },
  succeeded: { tone: "success", label: "Done" },
  failed: { tone: "danger", label: "Failed" },
};

const size = (b: number | null) =>
  b === null
    ? ""
    : b < 1024 * 1024
      ? `${Math.max(1, Math.round(b / 1024))} KB`
      : `${(b / 1024 / 1024).toFixed(1)} MB`;

export function ControlBackupSection() {
  const s = usePyo();
  if (!s.user.isAdmin)
    return (
      <Footnotes
        items={[{ icon: LockSimpleIcon, text: "Only the installation's admin manages backups." }]}
      />
    );
  const cb = s.controlBackup;
  return (
    <>
      <BackupForm
        key={JSON.stringify(cb?.settings)}
        saved={cb?.settings ?? null}
        title="Backups of Pyo"
        encryption="Encrypted with PYO_SECRET_KEY. Restoring needs that key, so keep it safe."
        onSave={(input) => api.saveBackupSettings(input)}
        onRun={() => void api.runBackup()}
        onRemove={() => void api.removeBackupSettings()}
      />
      {cb?.settings ? <History runs={cb.history} /> : null}
    </>
  );
}

type Draft = Omit<ControlBackupSettings, "hasSecret">;

/** Where backups go and when. Shared by Pyo's and teams' backups. */
export function BackupForm({
  saved,
  title,
  encryption,
  onSave,
  onRun,
  onRemove,
  canEdit = true,
  hideSchedule = false,
  bare = false,
  local = true,
}: {
  saved: ControlBackupSettings | null;
  /** The label over the first group (not shown when `bare`). */
  title: string;
  encryption: string;
  onSave: (
    input: Draft & { secretKey?: string },
  ) => Promise<{ ok: boolean } | null>;
  onRun: () => void;
  onRemove: () => void;
  canEdit?: boolean;
  /** Only where backups go (the schedule lives elsewhere). */
  hideSchedule?: boolean;
  /**
   * Inside a dialog that already names it: plain fields with the dialog's
   * buttons under them, and no labels or groups of its own.
   */
  bare?: boolean;
  /** Whether "This server" is there to pick for a first destination. */
  local?: boolean;
}) {
  // What the form starts from, and what Discard goes back to.
  const [start] = useState<Draft>(
    () =>
      saved ?? {
        destination: local ? "local" : "s3",
        localAvailable: local,
        enabled: true,
        schedule: "daily",
        hour: 2,
        keep: 14,
        endpoint: PROVIDERS[0].endpoint,
        region: PROVIDERS[0].region,
        bucket: "",
        prefix: "pyo-backups",
        accessKey: "",
      },
  );
  const [f, setF] = useState(start);
  const [secret, setSecret] = useState("");
  const [saving, setSaving] = useState(false);
  const [removing, setRemoving] = useState(false);
  const set = (p: Partial<Draft>) => setF((x) => ({ ...x, ...p }));

  const s3 = f.destination === "s3";
  const canPickLocal = f.localAvailable || f.destination === "local";
  const incomplete =
    s3 && (!f.bucket || !f.accessKey || (!secret && !saved?.hasSecret));
  const saveLabel = saving ? "Checking" : s3 ? "Save and test" : "Save";
  const edited = !!secret || JSON.stringify(f) !== JSON.stringify(start);
  // Nothing saved yet counts as unsaved: the defaults still need a Save.
  const dirty = !saved || edited;

  const save = async () => {
    setSaving(true);
    const res = await onSave({ ...f, secretKey: secret || undefined });
    setSaving(false);
    if (res?.ok) {
      setSecret("");
      toast({
        title: "Backups saved",
        description: "Test file written and removed.",
      });
    }
  };

  const hours = Array.from({ length: 24 }, (_, h) => (
    <option key={h} value={h}>
      {String(h).padStart(2, "0")}:00
    </option>
  ));
  const keeps = [7, 14, 30, 90].map((n) => (
    <option key={n} value={n}>
      {n} backups
    </option>
  ));
  const confirm = (
    <ConfirmDialog
      open={removing}
      onClose={() => setRemoving(false)}
      title="Turn off backups?"
      description="Existing backups stay."
      confirmLabel="Turn off"
      onConfirm={onRemove}
    />
  );

  if (bare)
    return (
      <div>
        <fieldset disabled={!canEdit} className="min-w-0 space-y-4 disabled:opacity-70">
          {hideSchedule ? null : (
            <>
              <Switch
                checked={f.enabled}
                onChange={(enabled) => set({ enabled })}
                label="Schedule"
                description="When off, back up by hand."
              />
              {f.enabled ? (
                <div className="grid gap-4 sm:grid-cols-3">
                  <Field label="How often">
                    {(p) => (
                      <Segmented
                        label="How often"
                        value={f.schedule}
                        onChange={(schedule) => set({ schedule })}
                        options={[
                          { value: "daily", label: "Daily" },
                          { value: "weekly", label: "Weekly" },
                        ]}
                        {...p}
                      />
                    )}
                  </Field>
                  <Field label="At (UTC)">
                    {(p) => (
                      <Select
                        {...p}
                        value={String(f.hour)}
                        onChange={(e) => set({ hour: Number(e.target.value) })}
                      >
                        {hours}
                      </Select>
                    )}
                  </Field>
                  <Field label="Keep the newest">
                    {(p) => (
                      <Select
                        {...p}
                        value={String(f.keep)}
                        onChange={(e) => set({ keep: Number(e.target.value) })}
                      >
                        {keeps}
                      </Select>
                    )}
                  </Field>
                </div>
              ) : null}
            </>
          )}
          <div className={`space-y-3 ${hideSchedule ? "" : "border-t border-border pt-4"}`}>
            {canPickLocal ? (
              <Segmented
                label="Destination"
                value={f.destination}
                onChange={(destination) => set({ destination })}
                options={[
                  {
                    value: "local",
                    label: "This server",
                    disabled: !f.localAvailable && f.destination !== "local",
                  },
                  { value: "s3", label: "S3-compatible" },
                ]}
              />
            ) : null}
            {s3 ? (
              <div>
                <div className="mb-3 flex flex-wrap gap-1.5">
                  {PROVIDERS.map((p) => (
                    <button
                      key={p.id}
                      type="button"
                      onClick={() => set({ endpoint: p.endpoint, region: p.region })}
                      className={`rounded-full border px-2.5 py-1 text-[12px] font-medium transition-colors ${f.endpoint === p.endpoint ? "border-foreground/20 bg-accent text-foreground" : "border-border text-muted-foreground hover:text-foreground"}`}
                    >
                      {p.label}
                    </button>
                  ))}
                </div>
                <div className="grid gap-4 sm:grid-cols-2">
                  {S3_FIELDS.map((x) => (
                    <Field key={x.key} label={x.label} className={x.wide ? "sm:col-span-2" : ""}>
                      {(p) => (
                        <Input
                          {...p}
                          mono
                          value={f[x.key]}
                          onChange={(e) => set({ [x.key]: e.target.value })}
                          placeholder={x.placeholder}
                        />
                      )}
                    </Field>
                  ))}
                  <Field
                    label="Secret access key"
                    hint={saved?.hasSecret ? SECRET_KEPT : undefined}
                    className="sm:col-span-2"
                  >
                    {(p) => (
                      <Input
                        {...p}
                        mono
                        type="password"
                        value={secret}
                        onChange={(e) => setSecret(e.target.value)}
                        placeholder={saved?.hasSecret ? "••••••••" : ""}
                      />
                    )}
                  </Field>
                </div>
              </div>
            ) : (
              <p className="text-[12.5px] text-muted-foreground">
                On this server only. Add an S3 bucket for off-site copies.
              </p>
            )}
          </div>
        </fieldset>
        {canEdit ? (
          <div className="mt-5 flex items-center justify-between gap-2 border-t border-border pt-4">
            {saved ? (
              <Button variant="ghost" size="sm" onClick={() => setRemoving(true)}>
                Turn off backups
              </Button>
            ) : (
              <span />
            )}
            <Button size="sm" disabled={saving || incomplete} onClick={() => void save()}>
              {saveLabel}
            </Button>
          </div>
        ) : null}
        {confirm}
        <p className="mt-4 flex items-start gap-1.5 text-[12px] leading-5 text-muted-foreground">
          <LockKeyIcon size={13} className="mt-[3px] shrink-0" />
          {encryption}
        </p>
      </div>
    );

  const provider = PROVIDERS.find((p) => p.endpoint === f.endpoint);
  const destination = (
    <fieldset disabled={!canEdit} className="min-w-0 disabled:opacity-70">
      <Group>
        {canPickLocal ? (
          <Row
            icon={HardDrivesIcon}
            title="Destination"
            subtitle={s3 ? "A bucket at a storage provider." : "Pyo's backup store."}
            right={
              <Select
                aria-label="Destination"
                className="w-40"
                value={f.destination}
                onChange={(e) => set({ destination: e.target.value as Draft["destination"] })}
              >
                <option value="local" disabled={!f.localAvailable && f.destination !== "local"}>
                  This server
                </option>
                <option value="s3">S3-compatible</option>
              </Select>
            }
          />
        ) : null}
        {s3 ? (
          <Row
            icon={CloudIcon}
            title="Provider"
            subtitle="Fills in the endpoint and region."
            right={
              <Select
                aria-label="Provider"
                className="w-40"
                value={provider?.id ?? ""}
                onChange={(e) => {
                  const p = PROVIDERS.find((x) => x.id === e.target.value);
                  if (p) set({ endpoint: p.endpoint, region: p.region });
                }}
              >
                <option value="" hidden>
                  Custom
                </option>
                {PROVIDERS.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
              </Select>
            }
          />
        ) : null}
        {s3
          ? S3_FIELDS.map((x) => {
              const input = (
                <Input
                  aria-label={x.label}
                  mono
                  className={x.wide ? "" : SHORT}
                  value={f[x.key]}
                  onChange={(e) => set({ [x.key]: e.target.value })}
                  placeholder={x.placeholder}
                />
              );
              return x.wide ? (
                <Row key={x.key} icon={x.icon} title={x.label}>
                  {input}
                </Row>
              ) : (
                <Row key={x.key} icon={x.icon} title={x.label} right={input} />
              );
            })
          : null}
        {s3 ? (
          <Row
            icon={KeyIcon}
            title="Secret access key"
            subtitle={saved?.hasSecret ? SECRET_KEPT : undefined}
            right={
              <Input
                aria-label="Secret access key"
                mono
                type="password"
                className={SHORT}
                value={secret}
                onChange={(e) => setSecret(e.target.value)}
                placeholder={saved?.hasSecret ? "••••••••" : ""}
              />
            }
          />
        ) : null}
      </Group>
    </fieldset>
  );

  return (
    <div className="space-y-7">
      {hideSchedule ? null : (
        <Section
          label={title}
          icon={DatabaseIcon}
          actions={
            saved ? (
              <Button variant="secondary" size="xs" onClick={onRun}>
                Back up now
              </Button>
            ) : undefined
          }
        >
          <fieldset disabled={!canEdit} className="min-w-0 disabled:opacity-70">
            <Group>
              <Row
                icon={CalendarCheckIcon}
                title="Schedule"
                subtitle="When off, back up by hand."
                right={
                  <Switch
                    ariaLabel="Schedule"
                    checked={f.enabled}
                    onChange={(enabled) => set({ enabled })}
                  />
                }
              />
              {f.enabled ? (
                <Row
                  icon={RepeatIcon}
                  title="How often"
                  right={
                    <Select
                      aria-label="How often"
                      className="w-40"
                      value={f.schedule}
                      onChange={(e) => set({ schedule: e.target.value as Draft["schedule"] })}
                    >
                      <option value="daily">Daily</option>
                      <option value="weekly">Weekly</option>
                    </Select>
                  }
                />
              ) : null}
              {f.enabled ? (
                <Row
                  icon={ClockIcon}
                  title="Time"
                  subtitle="Hours are in UTC."
                  right={
                    <Select
                      aria-label="Time (UTC)"
                      className="w-40"
                      value={String(f.hour)}
                      onChange={(e) => set({ hour: Number(e.target.value) })}
                    >
                      {hours}
                    </Select>
                  }
                />
              ) : null}
              {f.enabled ? (
                <Row
                  icon={StackIcon}
                  title="Keep the newest"
                  subtitle="Older backups are deleted."
                  right={
                    <Select
                      aria-label="Keep the newest"
                      className="w-40"
                      value={String(f.keep)}
                      onChange={(e) => set({ keep: Number(e.target.value) })}
                    >
                      {keeps}
                    </Select>
                  }
                />
              ) : null}
            </Group>
          </fieldset>
        </Section>
      )}
      <Section label={hideSchedule ? title : "Destination"} icon={HardDrivesIcon}>
        {destination}
        {canEdit && edited ? (
          <SaveBar
            label={saveLabel}
            disabled={saving || incomplete}
            onDiscard={() => {
              setF(start);
              setSecret("");
            }}
            onSave={() => void save()}
          />
        ) : canEdit && dirty ? (
          // Never saved and nothing changed: one button turns backups on
          // with the defaults shown.
          <div className="flex justify-end px-1 pt-1">
            <Button size="sm" disabled={saving || incomplete} onClick={() => void save()}>
              {saveLabel}
            </Button>
          </div>
        ) : null}
        <Footnotes
          items={[
            { icon: LockKeyIcon, text: encryption },
            ...(s3
              ? []
              : [{ icon: InfoIcon, text: "On this server only. Add an S3 bucket for off-site copies." }]),
            ...(saved ? [] : [{ icon: InfoIcon, text: "Backups are off until you save." }]),
          ]}
        />
      </Section>
      {canEdit && saved ? (
        <Group>
          <Row
            icon={PowerIcon}
            title="Turn off backups"
            subtitle="Existing backups stay."
            right={
              <Button variant="secondary" size="sm" onClick={() => setRemoving(true)}>
                Turn off
              </Button>
            }
          />
        </Group>
      ) : null}
      {confirm}
    </div>
  );
}

function History({ runs }: { runs: ControlBackupRun[] }) {
  const last = runs.find((r) => r.status === "succeeded");
  return (
    <Section label="Recent backups" icon={ClockCounterClockwiseIcon}>
      <Group>
        {runs.length ? (
          runs.map((r) => {
            const st = STATUS[r.status];
            const StatusIcon =
              r.status === "succeeded"
                ? CheckCircleIcon
                : r.status === "failed"
                  ? WarningCircleIcon
                  : ArrowClockwiseIcon;
            return (
              <Row
                key={r.id}
                iconNode={
                  <StatusIcon
                    size={15}
                    className={
                      r.status === "succeeded"
                        ? "text-success"
                        : r.status === "failed"
                          ? "text-destructive"
                          : ""
                    }
                  />
                }
                title={
                  <LabelRow>
                    {dateTime(r.createdAt)}
                    <Badge tone={st.tone}>{st.label}</Badge>
                    <Badge>{r.trigger === "manual" ? "Manual" : "Scheduled"}</Badge>
                  </LabelRow>
                }
                subtitle={
                  r.status === "failed" ? undefined : r.objectKey ? (
                    <LabelRow>
                      {size(r.sizeBytes)}
                      <Badge>{r.tables} tables</Badge>
                      <Badge mono>{r.objectKey}</Badge>
                    </LabelRow>
                  ) : (
                    "Waiting for the worker…"
                  )
                }
              >
                {r.status === "failed" && r.error ? (
                  <p className="break-words text-[12px] text-muted-foreground">{r.error}</p>
                ) : null}
              </Row>
            );
          })
        ) : (
          <p className="px-4 py-6 text-center text-[13px] text-muted-foreground">
            First run at the scheduled hour.
          </p>
        )}
      </Group>
      <Footnotes
        items={
          last
            ? [
                {
                  icon: CheckCircleIcon,
                  text: `Last good backup ${timeAgo(last.finishedAt ?? last.createdAt)}.`,
                },
              ]
            : runs.length
              ? [{ icon: WarningCircleIcon, text: "No good backup yet." }]
              : []
        }
      />
    </Section>
  );
}
