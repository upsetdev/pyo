import { useHosted } from "~/components/pyo/Managed";
import { LearnMore } from "~/components/ui/LearnMore";
import { MenuPath } from "~/components/ui/MenuPath";
import {
  ArchiveIcon,
  DeviceMobileIcon,
  ListMagnifyingGlassIcon,
  CaretRightIcon,
  CubeIcon,
  DatabaseIcon,
  KeyIcon,
  LockKeyIcon,
  ShieldCheckIcon,
  SwapIcon,
  TreeStructureIcon,
  UserGearIcon,
  VaultIcon,
  type Icon,
} from "@phosphor-icons/react";
import { createFileRoute } from "@tanstack/react-router";
import { useState, type ReactNode } from "react";
import { Badge, LabelRow, Status, type Tone } from "~/components/ui/Badge";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Select, Switch } from "~/components/ui/Field";
import { GroupedPage, Group, Row, Section } from "~/components/ui/Grouped";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { AppLink } from "~/components/ui/AppLink";
import { seo } from "~/lib/seo";
import { dateTime, plural, timeAgo } from "~/lib/pyo/format";
import { api, usePyo } from "~/lib/pyo/store";
import type {
  AgentScope,
  AuditIps,
  Cluster,
  ClusterSecurity,
} from "~/lib/pyo/types";

const AUDIT_IPS: { value: AuditIps; label: string }[] = [
  { value: "full", label: "Full addresses" },
  { value: "anonymized", label: "Anonymized" },
  { value: "none", label: "No addresses" },
];

// The team's security at a glance: each protection, whether it's in place,
// and what to do when it isn't. Clusters report theirs through the agent.
export const Route = createFileRoute("/_app/$team/security")({
  head: () => ({ meta: seo({ title: "Security" }) }),
  component: Security,
});

type Check = {
  icon: Icon;
  title: string;
  tone: Tone;
  status: string;
  /** One short line under the title. */
  detail: ReactNode;
  /** A control on the right, in place of the status. */
  action?: ReactNode;
  /** Under the row, full width: one line per cluster. */
  below?: ReactNode;
};

/** A check: what it is, one line about it, and its state or control on the right. */
function CheckRow({ c }: { c: Check }) {
  return (
    <Row
      icon={c.icon}
      title={c.title}
      subtitle={c.detail}
      right={c.action ?? <Status tone={c.tone} label={c.status} className="text-[12.5px] text-muted-foreground" />}
    >
      {c.below}
    </Row>
  );
}

const Code = ({ children }: { children: ReactNode }) => (
  <code className="rounded bg-muted px-1 py-px font-mono text-[11.5px] text-foreground/85">
    {children}
  </code>
);

/** One cluster's datastore encryption, as its agent reports it. */
function datastore(sec: ClusterSecurity | undefined): {
  tone: Tone;
  label: string;
} {
  if (!sec || sec.secretsEncryption === null)
    return { tone: "neutral", label: "Unknown" };
  if (sec.secretsEncryption === "secretbox")
    return { tone: "success", label: "Encrypted" };
  if (sec.secretsEncryption) return { tone: "warning", label: "Older encryption" };
  return { tone: "danger", label: "Off" };
}

/** One cluster's agent: what it may do there. */
function agentAccess(sc: AgentScope | null | undefined): { tone: Tone; label: string } {
  if (!sc) return { tone: "neutral", label: "Unknown" };
  if (sc.access === "full") return { tone: "warning", label: "Full access" };
  if (sc.admission !== "enforced") return { tone: "warning", label: "Not enforced" };
  return { tone: "success", label: "Limited" };
}

/** The switches the cluster's owner turned on, in words. */
function agentSwitches(sc: AgentScope): string[] {
  return [
    sc.policy.readOnly ? "read only" : "",
    sc.policy.noTerminal ? "terminals off" : "",
    sc.policy.noForceRemove ? "no forced server removal" : "",
    sc.servers ? "" : "can't manage servers",
  ].filter(Boolean);
}

function Security() {
  const s = usePyo();
  const [rotating, setRotating] = useState(false);
  // On a hosted Pyo the Pyo team backs up Pyo's own data.
  const hosted = useHosted();
  const teamId = s.currentTeamId;
  const role = s.members.find(
    (m) => m.teamId === teamId && m.email === s.user.email,
  )?.role;
  const admin = role === "owner" || role === "admin";
  const clusters = s.clusters.filter((c) => c.teamId === teamId);
  const projects = s.projects.filter((p) => p.teamId === teamId);
  const enc = s.encryption;
  const key = enc?.teams.find((t) => t.teamId === teamId);
  const reports = clusters.map((c) => ({ c, sec: c.capabilities.security }));
  const sum = (f: (x: ClusterSecurity) => number) =>
    reports.reduce((n, r) => n + (r.sec ? f(r.sec) : 0), 0);
  const namespaces = sum((x) => x.namespaces);
  const isolated = projects.filter((p) => p.networkIsolation).length;

  const perCluster = (
    render: (c: Cluster, sec?: ClusterSecurity) => ReactNode,
  ) =>
    reports.length ? (
      <ul className="space-y-1.5 pl-11 text-[12px] text-muted-foreground">
        {reports.map(({ c, sec }) => (
          <li key={c.id} className="flex flex-wrap items-center gap-x-2 gap-y-0.5">
            <TreeStructureIcon size={12} className="shrink-0" />
            <span className="font-medium text-foreground/85">{c.name}</span>
            {render(c, sec)}
          </li>
        ))}
      </ul>
    ) : null;

  const datastoreStates = reports.map((r) => datastore(r.sec));
  const allSecretbox =
    reports.length > 0 && datastoreStates.every((d) => d.label === "Encrypted");
  const anyOff = datastoreStates.some((d) => d.label === "Off");

  const team = s.teams.find((t) => t.id === teamId);
  const people = s.members.filter(
    (m) => m.teamId === teamId && m.status === "active",
  );
  const withTwoFactor = people.filter((m) => m.twoFactor).length;
  const required = !!team?.requireTwoFactor;
  const mine = !!s.user.twoFactor?.enabled;

  /** A cluster's state on its line: a dot and a word. */
  const state = (tone: Tone, label: string) => (
    <Status tone={tone} label={label} className="text-[12px] text-muted-foreground" />
  );

  const checks: Check[] = [
    {
      icon: DeviceMobileIcon,
      title: "Two-factor authentication",
      tone: required
        ? "success"
        : withTwoFactor === people.length && people.length
          ? "success"
          : "warning",
      status: required ? "Required" : "Not required",
      detail:
        admin && !required && !mine
          ? "Turn it on for your own account first, in your profile."
          : `${withTwoFactor} of ${plural(people.length, "member")} use it.${required ? " Required to open this team." : ""}`,
      action: admin ? (
        <Switch
          ariaLabel="Require two-factor authentication for members"
          checked={required}
          disabled={!required && !mine}
          onChange={(on) => {
            if (team) void api.setTeamSecurity(team.id, { requireTwoFactor: on });
          }}
        />
      ) : undefined,
    },
    {
      icon: ListMagnifyingGlassIcon,
      title: "Audit log",
      tone: "success",
      status:
        AUDIT_IPS.find((o) => o.value === (team?.auditIps ?? "full"))?.label ??
        "Full addresses",
      detail: "Who did what and from where, sign-ins included.",
      action: admin ? (
        <Select
          aria-label="Addresses in the audit log"
          value={team?.auditIps ?? "full"}
          onChange={(e) => {
            if (team)
              void api.setTeamSecurity(team.id, {
                auditIps: e.target.value as AuditIps,
              });
          }}
          className="!h-7 !w-auto text-[12px]"
        >
          {AUDIT_IPS.map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </Select>
      ) : undefined,
    },
    {
      icon: DatabaseIcon,
      title: "Secrets on your servers",
      tone: !reports.length
        ? "neutral"
        : allSecretbox
          ? "success"
          : anyOff
            ? "danger"
            : "warning",
      status: !reports.length
        ? "No clusters"
        : allSecretbox
          ? "Enabled"
          : anyOff
            ? `Off on ${datastoreStates.filter((d) => d.label === "Off").length} of ${reports.length}`
            : "Check clusters",
      detail: "Secrets encrypted on disk.",
      below: perCluster((_, sec) => {
        const d = datastore(sec);
        return (
          <>
            {state(d.tone, d.label)}
            {d.label === "Off" ? (
              <span>
                On the server: <Code>k3s secrets-encrypt enable</Code>, restart k3s, then{" "}
                <Code>k3s secrets-encrypt reencrypt</Code>
              </span>
            ) : d.label === "Unknown" ? (
              <span>Not reported yet.</span>
            ) : null}
          </>
        );
      }),
    },
    {
      icon: LockKeyIcon,
      title: "Environment variables",
      tone: enc?.enabled ? "success" : "danger",
      status: enc?.enabled ? "Encrypted" : "Not encrypted",
      detail: enc?.enabled ? (
        `Sealed with ${enc.cipher} and this team's key.`
      ) : hosted ? (
        "Not turned on for this Pyo yet."
      ) : (
        <>
          Set <Code>PYO_SECRET_KEY</Code> on the API. <LearnMore page="encryption" />
        </>
      ),
    },
    {
      icon: KeyIcon,
      title: "Team key",
      tone: key ? "success" : "neutral",
      status: key ? "In use" : "No key yet",
      detail: key
        ? `Made ${dateTime(key.keyCreatedAt)}${key.keyRewrappedAt ? `, re-wrapped ${timeAgo(key.keyRewrappedAt)}` : ""}.`
        : "Made on the first saved variable.",
      action:
        admin && key ? (
          <Button variant="secondary" size="xs" onClick={() => setRotating(true)}>
            Rotate
          </Button>
        ) : undefined,
    },
    {
      icon: VaultIcon,
      title: "Key storage",
      tone: hosted || enc?.provider === "openbao" ? "success" : "neutral",
      status: hosted
        ? "Managed"
        : enc?.provider === "openbao"
          ? "OpenBao"
          : "On this server",
      detail: hosted ? (
        "Wrapped with Pyo Cloud's master key, kept outside its database."
      ) : enc?.provider === "openbao" ? (
        <>
          Wrapped by <Code>{enc.kekId}</Code>.
        </>
      ) : (
        <>
          Local master key. <LearnMore page="encryption" />
        </>
      ),
    },
    {
      icon: CubeIcon,
      title: "Service sandboxing",
      tone: !namespaces
        ? "neutral"
        : sum((x) => x.podSecurityEnforced) === namespaces
          ? "success"
          : "warning",
      status: namespaces
        ? `${sum((x) => x.podSecurityEnforced)} of ${namespaces}`
        : "Nothing deployed",
      detail: namespaces
        ? `No privileged services. ${plural(sum((x) => x.podSecurityRestricted), "project")} meet the strictest level.`
        : "No privileged services.",
      below: namespaces
        ? perCluster((_, sec) =>
            sec ? (
              <span>
                {sec.podSecurityEnforced} of {sec.namespaces} sandboxed
              </span>
            ) : (
              <span>Not reported yet.</span>
            ),
          )
        : undefined,
    },
    {
      icon: TreeStructureIcon,
      title: "Network isolation",
      tone: !projects.length
        ? "neutral"
        : isolated === projects.length
          ? "success"
          : "warning",
      status: projects.length ? `${isolated} of ${projects.length}` : "No projects",
      detail: projects.length ? "Projects start isolated. Change it per project below." : "Projects start isolated.",
    },
    {
      icon: ArchiveIcon,
      title: "Backups of Pyo",
      // Only the installation's admin sees Pyo's backup settings, so for
      // anyone else on a self-hosted Pyo the state is unknown.
      tone:
        s.controlBackup?.settings || hosted
          ? "success"
          : s.user.isAdmin
            ? "warning"
            : "neutral",
      status: s.controlBackup?.settings
        ? "Enabled"
        : hosted
          ? "Managed"
          : s.user.isAdmin
            ? "Not set up"
            : "Admin's setting",
      detail: s.controlBackup?.settings ? (
        "Backed up, encrypted."
      ) : hosted ? (
        "The Pyo team runs them."
      ) : (
        <>
          Set up in <MenuPath steps={["Settings", "Backups"]} />.
        </>
      ),
    },
    (() => {
      const states = clusters.map((c) => agentAccess(c.capabilities.agentScope));
      const known = states.filter((a) => a.label !== "Unknown");
      const full = states.some((a) => a.label === "Full access");
      const loose = states.some((a) => a.label === "Not enforced");
      return {
        icon: UserGearIcon,
        title: "Agent access",
        tone: !clusters.length || !known.length
          ? "neutral"
          : full || loose
            ? "warning"
            : known.length === states.length
              ? "success"
              : "neutral",
        status: !clusters.length
          ? "No clusters"
          : !known.length
            ? "Not reported"
            : full
              ? "Full access"
              : loose
                ? "Not enforced"
                : known.length === states.length
                  ? "Limited"
                  : "Check clusters",
        detail: full
          ? "The agent can change anything on the cluster."
          : "The agent changes only what Pyo manages.",
        below: perCluster((c) => {
          const sc = c.capabilities.agentScope;
          const a = agentAccess(sc);
          const on = sc ? agentSwitches(sc) : [];
          return (
            <>
              {state(a.tone, a.label)}
              {!sc ? (
                <span>Not reported yet.</span>
              ) : sc.access === "full" ? (
                <span>It can change anything on this cluster.</span>
              ) : sc.admission === "unsupported" ? (
                <span>This cluster can't hold it to its limits.</span>
              ) : sc.admission === "missing" ? (
                <span>Its limits aren't enforced. Run the update command in its settings.</span>
              ) : null}
              {on.length ? <span>Your policy: {on.join(", ")}.</span> : null}
            </>
          );
        }),
      } satisfies Check;
    })(),
    (() => {
      const states = clusters.map((c) => {
        const p = c.capabilities.agentScope?.proxy;
        if (!p) return { tone: "neutral" as Tone, label: "Unknown" };
        return p.controllerReadsOtherSecrets || p.proxiesHaveCredentials
          ? { tone: "warning" as Tone, label: "Can read secrets" }
          : { tone: "success" as Tone, label: "Isolated" };
      });
      const known = states.filter((x) => x.label !== "Unknown");
      const exposed = states.some((x) => x.tone === "warning");
      return {
        icon: SwapIcon,
        title: "Gateway can't read your secrets",
        tone: !known.length ? "neutral" : exposed ? "warning" : known.length === states.length ? "success" : "neutral",
        status: !clusters.length
          ? "No clusters"
          : !known.length
            ? "Not reported"
            : exposed
              ? "Check clusters"
              : known.length === states.length
                ? "Isolated"
                : "Check clusters",
        detail: "It holds no credentials.",
        below: perCluster((c) => {
          const p = c.capabilities.agentScope?.proxy;
          const st = states[clusters.indexOf(c)];
          return (
            <>
              {state(st.tone, st.label)}
              {!p ? (
                <span>Not reported yet.</span>
              ) : p.controllerReadsOtherSecrets ? (
                <span>Can read other secrets.</span>
              ) : p.proxiesHaveCredentials ? (
                <span>Carries credentials.</span>
              ) : null}
            </>
          );
        }),
      } satisfies Check;
    })(),
  ];

  // A check counts when it's in place (success) or needs a look (warning,
  // danger). Neutral ones don't count: they don't apply yet (no clusters,
  // no projects, no key), aren't known, or are optional (local key storage).
  const counted = checks.filter((c) =>
    ["success", "warning", "danger"].includes(c.tone),
  );
  const good = counted.filter((c) => c.tone === "success").length;
  // Danger first: the subtitle names the worst one.
  const issues = counted
    .filter((c) => c.tone !== "success")
    .sort((a, b) => (b.tone === "danger" ? 1 : 0) - (a.tone === "danger" ? 1 : 0));
  const byTitle = (t: string) => checks.find((c) => c.title === t)!;
  const groups: { title: string; items: string[] }[] = [
    { title: "Access", items: ["Two-factor authentication", "Audit log"] },
    {
      title: "Encryption",
      items: ["Secrets on your servers", "Environment variables", "Team key", "Key storage"],
    },
    { title: "Services", items: ["Service sandboxing", "Network isolation"] },
    { title: "Pyo", items: ["Backups of Pyo", "Agent access", "Gateway can't read your secrets"] },
  ];

  return (
    <GroupedPage title="Security">
      <Group>
        <Row
          icon={ShieldCheckIcon}
          title={`${good} of ${counted.length} protections in place`}
          subtitle={
            issues.length ? (
              <LabelRow>
                {`${issues[0].title}: ${issues[0].status}`}
                {issues.length > 1 ? <Badge tone="warning">+{issues.length - 1} more below</Badge> : null}
              </LabelRow>
            ) : (
              "Everything Pyo checks is in place."
            )
          }
          right={
            <div className="hidden w-28 sm:block" aria-hidden>
              <div className="flex h-1.5 gap-0.5 overflow-hidden rounded-full">
                {counted.map((c) => (
                  <span
                    key={c.title}
                    className={`flex-1 ${c.tone === "success" ? "bg-success" : c.tone === "danger" ? "bg-destructive" : "bg-warning"}`}
                  />
                ))}
              </div>
            </div>
          }
        />
      </Group>

      {groups.map((g) => (
        <Section key={g.title} label={g.title}>
          <Group>
            {g.items.map((t) => (
              <CheckRow key={t} c={byTitle(t)} />
            ))}
            {g.title === "Access" ? (
              <AppLink
                href="/audit-log"
                className="flex items-center gap-3 px-3 py-2.5 text-[13px] font-medium transition-colors hover:bg-accent/60"
              >
                <span className="size-8 shrink-0" aria-hidden />
                <span className="flex-1">Open the audit log</span>
                <CaretRightIcon size={14} className="text-muted-foreground" />
              </AppLink>
            ) : null}
          </Group>
        </Section>
      ))}

      {projects.length ? (
        <Section label="Isolation per project">
          <Group>
            {projects.map((p) => (
              <Row
                key={p.id}
                icon={ProjectIcon}
                title={p.name}
                subtitle={
                  p.networkIsolation
                    ? "Only its own services and public ports reach it."
                    : "Any service on the cluster can reach it."
                }
                right={
                  <Switch
                    ariaLabel={`Isolate ${p.name}`}
                    checked={!!p.networkIsolation}
                    disabled={!admin}
                    onChange={(on) => void api.setProjectIsolation(p.id, on)}
                  />
                }
              />
            ))}
          </Group>
        </Section>
      ) : null}

      <ConfirmDialog
        open={rotating}
        onClose={() => setRotating(false)}
        tone="primary"
        title="Rotate this team's encryption key?"
        description="Running services aren't affected."
        confirmLabel="Rotate key"
        onConfirm={() => void api.rotateDataKey(teamId)}
      />
    </GroupedPage>
  );
}
