import { createFileRoute, useNavigate } from "@tanstack/react-router";
import {
  ArrowsClockwiseIcon,
  CalendarBlankIcon,
  ClockIcon,
  GaugeIcon,
  GraphicsCardIcon,
  IdentificationCardIcon,
  KeyIcon,
  LinkSimpleIcon,
  PlugsConnectedIcon,
  PlugsIcon,
  PulseIcon,
  RobotIcon,
  StackIcon,
  TagIcon,
  TextAaIcon,
  TrashIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { TagInput } from "~/components/ui/TagInput";
import { useId, useState } from "react";
import { RESERVED_CLUSTER_NAMES } from "~/lib/pyo/location";
import {
  AgentInstall,
  Command,
  useAutoUpdate,
} from "~/components/pyo/AgentInstall";
import { ClusterMtls } from "~/components/pyo/Mtls";
import { teamTailscale } from "~/components/pyo/Tailscale";
import { DATABASES_RESTART } from "~/components/pyo/UpdateSettings";
import {
  olderVersion,
  useHosted,
  usePyoVersion,
} from "~/components/pyo/Managed";
import { ClusterTraffic, ClusterTrafficMode } from "~/components/pyo/TrafficMode";
import { ClusterGateway } from "~/components/pyo/Gateway";
import { Badge, ClusterStatusBadge, Facts } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input } from "~/components/ui/Field";
import { DetailRow, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { clusterGpuParts, dateTime, timeAgo } from "~/lib/pyo/format";
import { DNS_LABEL } from "~/lib/pyo/format";
import { api, clusterByRef, clustersIn, listedServices, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Cluster } from "~/lib/pyo/types";
import { currentSlug } from "~/lib/pyo/paths";

/** Lets a row's line wrap where it's a sentence, not a name. */
const WRAP = "whitespace-normal";

const KEEPS_TAILSCALE =
  "Your team's Tailscale runs on this cluster. Set Tailscale up again after removing it.";

export const Route = createFileRoute(
  "/_app/$team/clusters/$clusterId/settings",
)({
  component: () => {
    const { clusterId } = Route.useParams();
    const c = clusterByRef(usePyo(), clusterId);
    return c ? <ClusterSettings key={c.id} c={c} /> : null;
  },
});

function ClusterSettings({ c }: { c: Cluster }) {
  const s = usePyo();
  const navigate = useNavigate();
  const id = useId();
  const [name, setName] = useState(c.name);
  const [tags, setTags] = useState<string[]>(c.tags ?? []);
  const [confirm, setConfirm] = useState<
    "rotate" | "remove" | "force" | null
  >(null);
  const [newToken, setNewToken] = useState<{
    token: string;
    command: string;
  } | null>(null);
  const apps = listedServices(s).filter((a) => a.clusterId === c.id);
  // It keeps the team's Tailscale: removing it means setting that up again.
  const keepsTailscale = teamTailscale(s)?.holderId === c.id;
  // Gone for 10 minutes: removable with its services (as the API allows).
  const gone = Date.now() - c.lastSeenAt >= 10 * 60_000;
  const install = c.capabilities.agentInstall;
  const refresh = useAutoUpdate(install?.command ?? "");
  // Its databases wait for the refresh command while the install is
  // outdated, or current except for roles they need (no `bundles`).
  const databasesWait =
    install?.state === "outdated" ||
    (install?.state === "roles" && install.bundles !== true);
  const autoUpdate = install?.autoUpdate;
  // A hosted Pyo's agents follow its version (automatic, or when the team says).
  const hosted = useHosted();
  const pyoVersion = usePyoVersion();
  const agentBehind =
    hosted === true && olderVersion(c.connection.agentVersion, pyoVersion);
  const agentUpdating =
    c.agentUpdate?.status === "pending" || c.agentUpdate?.status === "sent";
  const dirty = name !== c.name || tags.join() !== (c.tags ?? []).join();
  // The name is the cluster's URL, so it follows the same rules as on creation.
  const nameError = !DNS_LABEL.test(name)
    ? "Lowercase letters, digits and dashes."
    : RESERVED_CLUSTER_NAMES.includes(name)
      ? "A page uses that name. Pick another."
      : clustersIn(s).some((x) => x.name === name && x.id !== c.id)
        ? "A cluster with this name exists in this team."
        : "";
  // Shown once the name was changed, as the field's line.
  const shownError = dirty ? nameError : "";
  return (
    <div className="grid gap-x-6 gap-y-7 lg:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
      <div className="space-y-7">
        <Section label="Metadata" icon={IdentificationCardIcon}>
          <Group>
            <Row
              icon={TextAaIcon}
              title="Name"
              subtitle={
                shownError ? (
                  <span id={`${id}-name`} className="text-destructive">
                    {shownError}
                  </span>
                ) : undefined
              }
              right={
                <Input
                  aria-label="Name"
                  aria-invalid={shownError ? true : undefined}
                  aria-describedby={shownError ? `${id}-name` : undefined}
                  mono
                  className="!h-8 w-56 !text-[12.5px]"
                  value={name}
                  onChange={(e) => setName(e.target.value.toLowerCase())}
                />
              }
            />
            <Row
              icon={TagIcon}
              title="Tags"
              subtitle="Optional. Used to place services, e.g. production."
            >
              <TagInput
                aria-label="Tags"
                value={tags}
                onChange={setTags}
                placeholder="production"
              />
            </Row>
          </Group>
          {dirty ? (
            <SaveBar
              disabled={!!nameError}
              onDiscard={() => {
                setName(c.name);
                setTags(c.tags ?? []);
              }}
              onSave={() => {
                api.updateCluster(c.id, { name, tags });
                toast({ title: "Cluster saved" });
                if (name !== c.name)
                  void navigate({
                    to: "/$team/clusters/$clusterId/settings",
                    params: { team: currentSlug(), clusterId: name },
                    replace: true,
                  });
              }}
            />
          ) : null}
        </Section>
        <ClusterTraffic cluster={c} />
        <ClusterTrafficMode cluster={c} />
        <ClusterGateway cluster={c} />
        <ClusterMtls cluster={c} />
        <Section label="Danger zone" icon={WarningIcon} tone="danger">
          <Group tone="danger">
            <Row
              icon={KeyIcon}
              title="Rotate agent token"
              subtitle={
                <span className={WRAP}>
                  The agent loses access until you rerun the install command.
                </span>
              }
              right={
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() => setConfirm("rotate")}
                >
                  Rotate token
                </Button>
              }
            >
              {newToken ? (
                <AgentInstall
                  token={newToken.token}
                  command={newToken.command}
                  thisMachine={c.sameCluster}
                />
              ) : null}
            </Row>
            <Row
              icon={TrashIcon}
              title="Remove from Pyo"
              subtitle={
                <span className={WRAP}>
                  {!apps.length
                    ? "Forget this cluster and its servers."
                    : gone
                      ? `Unreachable, with ${apps.length} services.`
                      : `Move or delete its ${apps.length} services first.`}
                </span>
              }
              right={
                <Button
                  variant="secondary"
                  size="sm"
                  className="text-destructive"
                  disabled={apps.length > 0 && !gone}
                  onClick={() => setConfirm(apps.length ? "force" : "remove")}
                >
                  {apps.length && gone ? "Remove anyway" : "Remove"}
                </Button>
              }
            />
          </Group>
        </Section>
      </div>
      <Section label="Connection" icon={PlugsConnectedIcon}>
        <Group>
          <DetailRow icon={PulseIcon} label="Status">
            <ClusterStatusBadge status={c.status} />
          </DetailRow>
          <DetailRow icon={PlugsIcon} label="Method">
            <span className="truncate">Pyo agent (outbound)</span>
          </DetailRow>
          <DetailRow icon={ClockIcon} label="Last seen">
            {c.lastSeenAt ? timeAgo(c.lastSeenAt) : "Never"}
          </DetailRow>
          <DetailRow icon={LinkSimpleIcon} label="Connects to">
            <span
              className="truncate font-mono text-[12px]"
              title={s.agentApiUrl || undefined}
            >
              {s.agentApiUrl || "—"}
            </span>
          </DetailRow>
          <DetailRow icon={RobotIcon} label="Agent">
            <span className="inline-flex min-w-0 flex-wrap items-center justify-end gap-2">
              {c.connection.agentVersion ?? "—"}
              {agentBehind ? (
                agentUpdating ? (
                  <Badge tone="progress">Updating</Badge>
                ) : (
                  <>
                    <Badge tone="info">
                      <span
                        title={
                          c.agentUpdate?.status === "failed"
                            ? (c.agentUpdate.message ?? undefined)
                            : undefined
                        }
                      >
                        {c.agentUpdate?.status === "failed"
                          ? "Update failed"
                          : "Update available"}
                      </span>
                    </Badge>
                    <Button
                      size="xs"
                      variant="secondary"
                      onClick={() =>
                        void api.updateClusterAgent(c.id).then((r) => {
                          if (r) toast({ title: `Updating to ${pyoVersion}` });
                        })
                      }
                    >
                      Update
                    </Button>
                  </>
                )
              ) : null}
              {install?.state === "updating" ? (
                <Badge tone="progress">Updating</Badge>
              ) : install?.state === "outdated" ||
                install?.state === "roles" ? (
                <Badge tone="warning">
                  <span title={install.message}>Update needed</span>
                </Badge>
              ) : null}
            </span>
          </DetailRow>
          <DetailRow icon={StackIcon} label="Distribution">
            <span className="truncate">{`${c.distribution} ${c.version}`}</span>
          </DetailRow>
          <DetailRow icon={GaugeIcon} label="Metrics server">
            {c.capabilities.metricsServer ? "Installed" : "Missing"}
          </DetailRow>
          <DetailRow icon={GraphicsCardIcon} label="GPUs">
            <Facts parts={clusterGpuParts(c.capabilities.gpu)} />
          </DetailRow>
          <DetailRow icon={CalendarBlankIcon} label="Registered">
            {dateTime(c.createdAt)}
          </DetailRow>
        </Group>
        {install?.command ? (
          <Group>
            <Row
              icon={ArrowsClockwiseIcon}
              title="Refresh this cluster"
              subtitle="Applies Pyo's latest server settings."
            >
              <div className="space-y-2">
                {databasesWait && c.databasesRestart ? (
                  <p className="text-[12px] text-muted-foreground">
                    {DATABASES_RESTART}.
                  </p>
                ) : null}
                {refresh.checkbox}
                <Command value={refresh.command} />
                {autoUpdate ? (
                  <p
                    className={`text-[12px] ${autoUpdate.state === "error" ? "text-warning" : "text-muted-foreground"}`}
                  >
                    {autoUpdate.message}
                  </p>
                ) : null}
              </div>
            </Row>
          </Group>
        ) : null}
      </Section>
      <ConfirmDialog
        open={confirm === "rotate"}
        onClose={() => setConfirm(null)}
        tone="primary"
        title={`Rotate the agent token of ${c.name}?`}
        description="Run the new command to reconnect."
        confirmLabel="Rotate token"
        onConfirm={() => {
          // Where Pyo runs, the command reaches Pyo on this machine.
          void api.rotateAgentToken(c.id, c.sameCluster).then((t) => t && setNewToken(t));
        }}
      />
      <ConfirmDialog
        open={confirm === "remove"}
        onClose={() => setConfirm(null)}
        title={`Remove ${c.name}?`}
        description={`Removes the cluster ${c.name} from Pyo. Nothing on the cluster is deleted.${keepsTailscale ? ` ${KEEPS_TAILSCALE}` : ""}`}
        confirmLabel="Remove cluster"
        onConfirm={() => {
          api.removeCluster(c.id);
          toast({ title: `Removed ${c.name}` });
          void navigate({
            to: "/$team/clusters",
            params: { team: currentSlug() },
          });
        }}
      />
      <ConfirmDialog
        open={confirm === "force"}
        onClose={() => setConfirm(null)}
        title={`Remove ${c.name} anyway?`}
        description={`Pyo forgets the cluster ${c.name} and its services, databases and volumes. Nothing on the cluster is deleted.${keepsTailscale ? ` ${KEEPS_TAILSCALE}` : ""}`}
        confirmLabel="Remove cluster"
        onConfirm={() => {
          void api.removeCluster(c.id, true).then((r) => {
            if (!r) return;
            toast({ title: `Removed ${c.name}` });
            void navigate({
              to: "/$team/clusters",
              params: { team: currentSlug() },
            });
          });
        }}
      />
    </div>
  );
}
