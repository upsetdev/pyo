import { createFileRoute, useNavigate } from "@tanstack/react-router";
import { projectPrompts } from "~/components/pyo/AgentPrompts";
import { DeleteProjectDialog } from "~/components/pyo/VolumeDialogs";
import { useState } from "react";
import { DeployHooksPanel } from "~/components/pyo/DeployHooks";
import { useProjectForm } from "~/components/pyo/ProjectDialog";
import {
  projectSettingsNav,
  SettingsFrame,
} from "~/components/pyo/SettingsFrame";
import { Button } from "~/components/ui/Button";
import {
  CalendarIcon,
  HashIcon,
  InfoIcon,
  LinkSimpleIcon,
  NotePencilIcon,
  TextAaIcon,
  TrashIcon,
  TreeStructureIcon,
  WarningIcon,
  FileTextIcon,
} from "@phosphor-icons/react";
import { Input } from "~/components/ui/Field";
import { Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { CopyButton } from "~/components/ui/Table";
import { dateTime, plural } from "~/lib/pyo/format";
import { api, listedServices, usePyo, projectIdOf } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Project } from "~/lib/pyo/types";
import { currentSlug } from "~/lib/pyo/paths";

export const Route = createFileRoute("/_app/$team/$projectId/settings")({
  component: function ProjectSettingsRoute() {
    const projectId = projectIdOf(Route.useParams());
    const project = usePyo().projects.find((p) => p.id === projectId);
    return project ? (
      <SettingsFrame items={projectSettingsNav(project.id)} prompts={projectPrompts(project.name)}>
        <ProjectSettings key={project.id} project={project} />
      </SettingsFrame>
    ) : null;
  },
});

function ProjectSettings({ project }: { project: Project }) {
  const s = usePyo();
  const navigate = useNavigate();
  const f = useProjectForm(project);
  const [deleting, setDeleting] = useState(false);
  const apps = listedServices(s).filter((a) => a.projectId === project.id);
  const composeFile = apps.find((a) => a.compose?.file)?.compose?.file;
  const clusters = [
    ...new Set(
      apps
        .map((a) => s.clusters.find((c) => c.id === a.clusterId)?.name)
        .filter(Boolean),
    ),
  ];
  const dirty =
    f.name.trim() !== project.name ||
    f.description.trim() !== project.description;

  const save = () => {
    f.setTouched(true);
    if (!f.valid) return;
    api.updateProject(project.id, {
      name: f.name.trim(),
      description: f.description.trim(),
    });
    toast({ title: "Project saved" });
  };
  const nameError = f.touched ? f.errors.name : "";

  return (
    <>
      <Section label="General" icon={ProjectIcon}>
        <Group>
          <Row
            icon={TextAaIcon}
            title="Name"
            subtitle={nameError ? <span className="text-destructive">{nameError}</span> : undefined}
            right={
              <Input
                aria-label="Project name"
                className="!h-8 w-56 !text-[12.5px]"
                value={f.name}
                onChange={(e) => f.setName(e.target.value)}
              />
            }
          />
          <Row icon={NotePencilIcon} title="Description" subtitle="Optional.">
            <Input
              aria-label="Description"
              className="!h-8 !text-[12.5px]"
              value={f.description}
              onChange={(e) => f.setDescription(e.target.value)}
            />
          </Row>
        </Group>
        {dirty ? (
          <SaveBar
            onDiscard={() => {
              f.setName(project.name);
              f.setDescription(project.description);
            }}
            onSave={save}
          />
        ) : null}
      </Section>

      <Section label="Details" icon={InfoIcon}>
        <Group>
          <Row
            icon={HashIcon}
            title="Project ID"
            subtitle={<code className="font-mono text-[11.5px]">{project.id}</code>}
            right={<CopyButton value={project.id} label="Copy project ID" />}
          />
          <Row
            icon={LinkSimpleIcon}
            title="Slug"
            subtitle={<code className="font-mono text-[11.5px]">{project.namespace}</code>}
            right={<CopyButton value={project.namespace} label="Copy slug" />}
          />
          {composeFile ? (
            <Row
              icon={FileTextIcon}
              title="Compose file"
              subtitle={
                <>
                  <code className="font-mono text-[11.5px]">{composeFile}</code>. pyo deploy -f applies changes in it.
                </>
              }
            />
          ) : null}
          <Row
            icon={TreeStructureIcon}
            title="Clusters"
            subtitle={clusters.length ? clusters.join(", ") : "None yet"}
          />
          <Row icon={CalendarIcon} title="Created" subtitle={dateTime(project.createdAt)} />
        </Group>
      </Section>

      <DeployHooksPanel projectId={project.id} />

      <Section label="Danger zone" icon={WarningIcon} tone="danger">
        <Group>
          <Row
            icon={TrashIcon}
            title="Delete project"
            subtitle={`Removes ${plural(apps.length, "service")} from Pyo.`}
            right={
              <Button
                variant="secondary"
                size="sm"
                className="text-destructive"
                onClick={() => setDeleting(true)}
              >
                Delete
              </Button>
            }
          />
        </Group>
      </Section>

      <DeleteProjectDialog
        open={deleting}
        onClose={() => setDeleting(false)}
        project={project}
        services={apps.length}
        onDeleted={() => {
          void navigate({
            to: "/$team/projects",
            params: { team: currentSlug() },
          });
        }}
      />
    </>
  );
}
