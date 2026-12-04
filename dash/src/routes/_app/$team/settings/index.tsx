import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import {
  CubeIcon,
  DownloadSimpleIcon,
  GearSixIcon,
  HashIcon,
  InfoIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  RobotIcon,
  TrashIcon,
  UsersThreeIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { Input, Select, Switch } from "~/components/ui/Field";
import { Footnotes, Group, Row, Section } from "~/components/ui/Grouped";
import {
  api,
  clustersIn,
  currentTeam,
  getState,
  isTeamAdmin,
  isTeamOwner,
  roleIn,
  sandboxServersIn,
  usePyo,
} from "~/lib/pyo/store";
import { SandboxLimitsPanel } from "~/components/pyo/sandbox/SandboxLimits";
import { useHosted } from "~/components/pyo/Managed";
import { toast } from "~/lib/pyo/toast";
import type { Team } from "~/lib/pyo/types";
import { CopyButton } from "~/components/ui/Table";

export const Route = createFileRoute("/_app/$team/settings/")({
  component: () => {
    const ws = currentTeam(usePyo());
    return ws ? <TeamSettings key={ws.id} ws={ws} /> : null;
  },
});

function TeamSettings({ ws }: { ws: Team }) {
  const s = usePyo();
  const navigate = useNavigate();
  const [name, setName] = useState(ws.name);
  const [description, setDescription] = useState(ws.description);
  const [defaultClusterId, setDefaultCluster] = useState(
    ws.defaultClusterId ?? "",
  );
  const [deleting, setDeleting] = useState(false);
  const hosted = useHosted();
  // Only owners and admins save. Everyone else sees the values.
  const role = roleIn(s, ws.id);
  const admin = isTeamAdmin(role);
  // Only owners delete the team. The API refuses everyone else.
  const owner = isTeamOwner(role);
  const dirty =
    name !== ws.name ||
    description !== ws.description ||
    defaultClusterId !== (ws.defaultClusterId ?? "");
  const nameError = !name.trim() ? "Name is required." : "";

  const save = async () => {
    const res = await api.updateTeam(ws.id, {
      name: name.trim(),
      description,
      defaultClusterId: defaultClusterId || undefined,
    });
    if (!res) return;
    toast({ title: "Team saved" });
    // A new name can mean a new slug; keep the URL in step.
    const slug = res.slug ?? getState().teams.find((t) => t.id === ws.id)?.slug;
    if (slug && slug !== ws.slug)
      void navigate({ to: "/$team/settings", params: { team: slug }, replace: true });
  };
  const discard = () => {
    setName(ws.name);
    setDescription(ws.description);
    setDefaultCluster(ws.defaultClusterId ?? "");
  };

  return (
    <>
      <Section label="General" icon={GearSixIcon}>
        <Group>
          <Row
            icon={UsersThreeIcon}
            title="Team name"
            subtitle={nameError ? <span className="text-destructive">{nameError}</span> : undefined}
            right={
              <Input
                aria-label="Team name"
                className="!h-8 w-56 !text-[12.5px]"
                value={name}
                disabled={!admin}
                onChange={(e) => setName(e.target.value)}
              />
            }
          />
          <Row
            icon={HashIcon}
            title="Team ID"
            subtitle={<code className="font-mono text-[11.5px]">{ws.id}</code>}
            right={<CopyButton value={ws.id} label="Copy team ID" />}
          />
          <Row
            icon={LinkSimpleIcon}
            title="Slug"
            subtitle={<code className="font-mono text-[11.5px]">{ws.slug}</code>}
            right={<CopyButton value={ws.slug} label="Copy slug" />}
          />
          <Row
            icon={CubeIcon}
            title="Default cluster"
            subtitle="Preselected when deploying"
            right={
              <Select
                aria-label="Default cluster"
                className="w-48"
                value={defaultClusterId}
                disabled={!admin}
                onChange={(e) => setDefaultCluster(e.target.value)}
              >
                <option value="">None</option>
                {clustersIn(s).map((c) => (
                  <option key={c.id} value={c.id}>
                    {c.name}
                  </option>
                ))}
              </Select>
            }
          />
        </Group>
        {admin && dirty ? (
          <div className="flex items-center justify-end gap-2 px-1 pt-1">
            <span className="mr-auto text-[12px] text-muted-foreground">Unsaved changes</span>
            <Button size="sm" variant="ghost" onClick={discard}>
              Discard
            </Button>
            <Button size="sm" disabled={!!nameError} onClick={() => void save()}>
              Save
            </Button>
          </div>
        ) : null}
        <Footnotes
          items={[
            { icon: InfoIcon, text: "The team ID and slug work wherever the API and MCP tools take a team." },
            ...(admin ? [] : [{ icon: LockSimpleIcon, text: READ_ONLY }]),
          ]}
        />
      </Section>
      {hosted ? (
        <Section label="Agents" icon={RobotIcon}>
          <Group>
            <Row
              icon={DownloadSimpleIcon}
              title="Update agents automatically"
              subtitle="When off, you update each cluster from its settings."
              right={
                <Switch
                  ariaLabel="Update agents automatically"
                  checked={(ws.agentUpdates ?? "auto") === "auto"}
                  disabled={!admin}
                  onChange={(v) => {
                    void api.updateTeam(ws.id, { agentUpdates: v ? "auto" : "manual" }).then((r) => {
                      if (r)
                        toast({
                          title: v ? "Agents update automatically" : "You choose when agents update",
                        });
                    });
                  }}
                />
              }
            />
          </Group>
        </Section>
      ) : null}
      {sandboxServersIn(s, ws.id).length &&
      (s.user.isAdmin || (admin && sandboxServersIn(s, ws.id).every((x) => x.teamId))) ? (
        <SandboxLimitsPanel teamId={ws.id} />
      ) : null}
      {owner ? (
        <>
          <Section label="Danger zone" icon={WarningIcon} tone="danger">
            <Group>
              <Row
                icon={TrashIcon}
                title="Delete team"
                subtitle={s.teams.length < 2 ? "You need at least one team." : "Delete its services first."}
                right={
                  <Button
                    variant="secondary"
                    size="sm"
                    className="text-destructive"
                    disabled={s.teams.length < 2}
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
            title={`Delete ${ws.name}?`}
            description={`Deletes the team ${ws.name}. Nothing on its clusters is touched.`}
            confirmLabel="Delete team"
            onConfirm={async () => {
              if (!(await api.deleteTeam(ws.id))) return;
              toast({ title: `Deleted ${ws.name}` });
              void navigate({ to: "/" });
            }}
          />
        </>
      ) : null}
    </>
  );
}

/** Shown to members who can't change a panel's settings. */
const READ_ONLY = "An owner or admin can change this.";
