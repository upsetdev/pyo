import {
  ArrowSquareOutIcon,
  BracketsCurlyIcon,
  CheckCircleIcon,
  CircleDashedIcon,
  ClockCounterClockwiseIcon,
  CursorClickIcon,
  DatabaseIcon,
  GlobeSimpleIcon,
  HardDrivesIcon,
  HashIcon,
  type Icon,
  InfoIcon,
  RocketLaunchIcon,
  ShareNetworkIcon,
  StackIcon,
  TargetIcon,
  TreeStructureIcon,
  UserIcon,
  UsersThreeIcon,
  WarningIcon,
  XCircleIcon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { activityLink } from "~/components/pyo/widgets";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { ButtonLink } from "~/components/ui/Button";
import { Sheet } from "~/components/ui/Dialog";
import { FilterChip } from "~/components/ui/FilterChip";
import { Footnotes, Group, GroupedPage, Row, Section } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { CopyButton, SearchInput } from "~/components/ui/Table";
import { byDay, clockTime } from "~/lib/pyo/days";
import { dateTime } from "~/lib/pyo/format";
import { activityIn, projectsIn, usePyo } from "~/lib/pyo/store";
import type { ActivityEvent } from "~/lib/pyo/types";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/activity")({
  head: () => ({ meta: seo({ title: "Activity" }) }),
  component: ActivityPage,
});

// What happened in the team, newest first, by day: deploys, changes,
// servers, members. A row opens its details.

const GROUPS: Record<string, { label: string; icon: Icon }> = {
  deployment: { label: "Deployments", icon: RocketLaunchIcon },
  service: { label: "Services", icon: StackIcon },
  project: { label: "Projects", icon: ProjectIcon },
  env: { label: "Environment", icon: BracketsCurlyIcon },
  domain: { label: "Domains", icon: GlobeSimpleIcon },
  network: { label: "Networking", icon: ShareNetworkIcon },
  cluster: { label: "Clusters", icon: TreeStructureIcon },
  server: { label: "Servers", icon: HardDrivesIcon },
  volume: { label: "Storage", icon: DatabaseIcon },
  team: { label: "Team", icon: UsersThreeIcon },
  member: { label: "Members", icon: UserIcon },
};

const STATUSES: Record<ActivityEvent["status"], string> = {
  success: "Success",
  failure: "Failure",
  warning: "Warning",
  info: "Info",
};

const iconOf = (e: ActivityEvent) => GROUPS[e.type.split(".")[0]]?.icon ?? CircleDashedIcon;

function ActivityPage() {
  const s = usePyo();
  const [q, setQ] = useState("");
  const [group, setGroup] = useState("all");
  const [status, setStatus] = useState("all");
  const [project, setProject] = useState("all");
  const [open, setOpen] = useState<ActivityEvent | null>(null);
  const openLink = open ? activityLink(open) : null;
  const all = activityIn(s);
  const events = all.filter(
    (e) =>
      (!q || e.title.toLowerCase().includes(q.toLowerCase()) || e.actor.name.toLowerCase().includes(q.toLowerCase())) &&
      (group === "all" || e.type.startsWith(`${group}.`)) &&
      (status === "all" || e.status === status) &&
      (project === "all" || e.projectId === project),
  );
  const shown = events.slice(0, 200);
  const projects = projectsIn(s);
  const filtered = !!(q || group !== "all" || status !== "all" || project !== "all");

  return (
    <GroupedPage
      title="Activity"
      actions={<SearchInput value={q} onChange={setQ} placeholder="Search" label="Search events or people" className="w-48" />}
    >
      <div className="flex flex-wrap items-center gap-1.5">
        <FilterChip
          icon={StackIcon}
          label={GROUPS[group]?.label ?? "All types"}
          active={group !== "all"}
          menuLabel="Type"
          items={[{ value: "all", label: "All types" }, ...Object.entries(GROUPS).map(([value, g]) => ({ value, label: g.label }))]}
          value={group}
          onChange={setGroup}
        />
        <FilterChip
          icon={CheckCircleIcon}
          label={STATUSES[status as ActivityEvent["status"]] ?? "Any status"}
          active={status !== "all"}
          menuLabel="Status"
          items={[{ value: "all", label: "Any status" }, ...Object.entries(STATUSES).map(([value, label]) => ({ value, label }))]}
          value={status}
          onChange={setStatus}
        />
        {projects.length ? (
          <FilterChip
            icon={ProjectIcon}
            label={projects.find((p) => p.id === project)?.name ?? "All projects"}
            active={project !== "all"}
            menuLabel="Project"
            items={[{ value: "all", label: "All projects" }, ...projects.map((p) => ({ value: p.id, label: p.name }))]}
            value={project}
            onChange={setProject}
          />
        ) : null}
        {filtered ? (
          <button
            type="button"
            onClick={() => {
              setQ("");
              setGroup("all");
              setStatus("all");
              setProject("all");
            }}
            className="ml-1 text-[12px] text-muted-foreground transition-colors hover:text-foreground"
          >
            Clear
          </button>
        ) : null}
      </div>

      {shown.length ? (
        byDay(shown).map(([label, list]) => (
          <Section key={label} label={label}>
            <Group>
              {list.map((e) => (
                <Row
                  key={e.id}
                  icon={iconOf(e)}
                  title={
                    <span className="flex items-center gap-2">
                      {e.status === "failure" ? (
                        <Badge tone="danger">Failed</Badge>
                      ) : e.status === "warning" ? (
                        <Badge tone="warning">Warning</Badge>
                      ) : null}
                      <span className="truncate">{e.title}</span>
                    </span>
                  }
                  subtitle={
                    <LabelRow>
                      {[e.actor.name, e.target.label]
                        .filter(Boolean)
                        .map((x, i) => (i ? <Badge key={i}>{x}</Badge> : <span key={i}>{x}</span>))}
                    </LabelRow>
                  }
                  right={
                    <span className="text-[12px] tabular-nums text-muted-foreground" title={dateTime(e.at)}>
                      {clockTime(e.at)}
                    </span>
                  }
                  onClick={() => setOpen(e)}
                />
              ))}
            </Group>
          </Section>
        ))
      ) : (
        <Group>
          <Row icon={ClockCounterClockwiseIcon} title={all.length ? "No events match" : "Nothing yet"} />
        </Group>
      )}

      <Footnotes
        items={[
          {
            icon: InfoIcon,
            text:
              events.length > shown.length
                ? `Showing the newest ${shown.length} of ${events.length} events.`
                : `${events.length} ${events.length === 1 ? "event" : "events"}.`,
          },
          { icon: CursorClickIcon, text: "Select an event to see its details." },
        ]}
      />

      <Sheet
        open={!!open}
        onClose={() => setOpen(null)}
        title={open?.title ?? ""}
        description={open ? dateTime(open.at) : undefined}
        bare
        footer={
          openLink?.label ? (
            <ButtonLink href={openLink.href} size="sm">
              <ArrowSquareOutIcon size={13} /> {openLink.label}
            </ButtonLink>
          ) : null
        }
      >
        {open ? (
          <>
            <Section label="What">
              <Group>
                <Row
                  iconNode={
                    open.status === "failure" ? (
                      <XCircleIcon size={15} weight="fill" className="text-destructive" />
                    ) : open.status === "warning" ? (
                      <WarningIcon size={15} weight="fill" className="text-warning" />
                    ) : open.status === "success" ? (
                      <CheckCircleIcon size={15} weight="fill" className="text-success" />
                    ) : (
                      <InfoIcon size={15} weight="fill" className="text-muted-foreground" />
                    )
                  }
                  title={STATUSES[open.status]}
                  subtitle="Status"
                />
                <Row icon={iconOf(open)} title={<span className="font-mono text-[12px]">{open.type}</span>} subtitle="Type" />
                <Row icon={TargetIcon} title={open.target.label} subtitle={
                    <LabelRow>
                      Target
                      <Badge>{open.target.kind}</Badge>
                    </LabelRow>
                  }
                />
              </Group>
            </Section>
            <Section label="Who and where">
              <Group>
                <Row
                  icon={UserIcon}
                  title={open.actor.name}
                  subtitle={open.actor.kind === "system" ? "Pyo, on its own" : "Person"}
                />
                {open.projectId ? (
                  <Row
                    icon={ProjectIcon}
                    title={s.projects.find((p) => p.id === open.projectId)?.name ?? "Deleted"}
                    subtitle="Project"
                  />
                ) : null}
                {open.clusterId ? (
                  <Row
                    icon={TreeStructureIcon}
                    title={s.clusters.find((c) => c.id === open.clusterId)?.name ?? "Removed"}
                    subtitle="Cluster"
                  />
                ) : null}
              </Group>
            </Section>
            {Object.keys(open.details).length ? (
              <Section label="Details">
                <Group>
                  {Object.entries(open.details).map(([k, v]) => (
                    <Row key={k} title={<span className="break-all">{v}</span>} subtitle={k} />
                  ))}
                </Group>
              </Section>
            ) : null}
            <Section>
              <Group>
                <Row
                  icon={HashIcon}
                  title={<span className="font-mono text-[12px]">{open.id}</span>}
                  subtitle="Event ID"
                  right={<CopyButton value={open.id} label="Copy event ID" />}
                />
              </Group>
            </Section>
          </>
        ) : null}
      </Sheet>
    </GroupedPage>
  );
}
