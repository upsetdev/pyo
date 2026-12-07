import {
  CheckCircleIcon,
  ClockIcon,
  KeyIcon,
  PlugsConnectedIcon,
  PlusCircleIcon,
  ShieldCheckIcon,
  TerminalWindowIcon,
  TextAaIcon,
  TrashIcon,
  UsersThreeIcon,
  XCircleIcon,
} from "@phosphor-icons/react";
import { useEffect, useState } from "react";
import { fetchMcpCalls, type McpCall } from "~/lib/pyo/backend";
import { Badge, LabelRow, type Tone } from "~/components/ui/Badge";
import { Button, buttonClass } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input, Segmented } from "~/components/ui/Field";
import { Group, Row, Section } from "~/components/ui/Grouped";
import { StatusNote } from "~/components/ui/StatusNote";
import { Select } from "~/components/ui/Select";
import { Panel } from "~/components/ui/Panel";
import { CopyButton } from "~/components/ui/Table";
import { timeAgo } from "~/lib/pyo/format";
import { cursorInstallLink, vscodeInstallLink } from "~/lib/pyo/mcpInstall";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { ApiKeyAccess, ApiToken, OAuthGrant } from "~/lib/pyo/types";

// Two ways in besides the dashboard, both acting as you with your
// permissions in every team: API keys for scripts calling the REST API, and
// AI assistants over MCP, which sign in with OAuth (you approve them in the
// browser; no key to paste).

/** A field on a row's right, as on the settings pages. */
const FIELD = "!h-8 w-56 !text-[12.5px]";

function Snippet({ value }: { value: string }) {
  return (
    <div className="flex items-start gap-2 rounded-xl border border-frame-border bg-foreground/[0.04] px-3 py-2">
      <pre className="min-w-0 flex-1 whitespace-pre-wrap break-all font-mono text-[11.5px]">
        {value}
      </pre>
      <CopyButton value={value} label="Copy" />
    </div>
  );
}

const ACCESS: { value: ApiKeyAccess; label: string; hint: string }[] = [
  {
    value: "read",
    label: "Read only",
    hint: "See services, deployments, logs and servers.",
  },
  {
    value: "deploy",
    label: "Deploy",
    hint: "Also deploy, roll back, restart, stop and scale services.",
  },
  {
    value: "sandboxes",
    label: "Sandboxes",
    hint: "Also create and use sandboxes.",
  },
  {
    value: "full",
    label: "Full access",
    hint: "Anything you can do, except manage your account and keys.",
  },
];

const EXPIRY = [
  { value: "30", label: "30 days" },
  { value: "90", label: "90 days" },
  { value: "365", label: "1 year" },
  { value: "never", label: "Never" },
] as const;
type Expiry = (typeof EXPIRY)[number]["value"];

/** "expires in 12 days", "expired" or "never expires"; amber within a week. */
function keyExpiry(t: ApiToken, now = Date.now()): { text: string; tone: Tone } {
  if (!t.expiresAt) return { text: "never expires", tone: "neutral" };
  const left = Math.ceil((t.expiresAt - now) / 86_400_000);
  if (left <= 0) return { text: "expired", tone: "danger" };
  return {
    text: `expires in ${left} day${left === 1 ? "" : "s"}`,
    tone: left <= 7 ? "warning" : "neutral",
  };
}

function baseUrl(publicUrl?: string) {
  return (
    publicUrl || (typeof window === "undefined" ? "" : window.location.origin)
  ).replace(/\/$/, "");
}

export function ApiTokensPanel() {
  const s = usePyo();
  const [name, setName] = useState("");
  const [creating, setCreating] = useState(false);
  const [fresh, setFresh] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<ApiToken | null>(null);
  const [access, setAccess] = useState<ApiKeyAccess>("deploy");
  // Shown once any team can use a sandbox server.
  const sandboxes = s.sandboxServers.length > 0;
  const [team, setTeam] = useState("all");
  const [expiry, setExpiry] = useState<Expiry>("90");
  const teamName = (id: string) =>
    s.teams.find((t) => t.id === id)?.name ?? "a team you left";
  const scope = (t: ApiToken) => [
    ACCESS.find((a) => a.value === t.access)?.label ?? t.access,
    t.teamIds ? t.teamIds.map(teamName).join(", ") : "All teams",
  ];
  const key = fresh ?? "<your key>";
  const example = `curl ${baseUrl(s.email?.publicUrl)}/api/v1/state \\\n  -H "Authorization: Bearer ${key}"`;
  const cli = `export PYO_URL=${baseUrl(s.email?.publicUrl)}\nexport PYO_API_KEY=${key}\npyo whoami`;

  return (
    <>
      <Section label="Your keys" icon={KeyIcon}>
        {fresh ? (
          <StatusNote
            tone="success"
            icon={<CheckCircleIcon size={15} weight="fill" />}
            title="Your new key"
            label="New key"
          >
            <p>Copy it now. It isn't shown again.</p>
            <div className="mt-2">
              <Snippet value={fresh} />
            </div>
          </StatusNote>
        ) : null}
        <Group>
          {s.apiTokens.length ? (
            s.apiTokens.map((t) => (
              <Row
                key={t.id}
                icon={KeyIcon}
                title={t.name}
                subtitle={
                  <LabelRow>
                    <span className="font-mono">{t.prefix}…</span>
                    {scope(t).map((x, i) => (
                      <Badge key={i}>{x}</Badge>
                    ))}
                    <Badge>created {timeAgo(t.createdAt)}</Badge>
                    <Badge>{t.lastUsedAt ? `used ${timeAgo(t.lastUsedAt)}` : "never used"}</Badge>
                    <Badge tone={keyExpiry(t).tone}>{keyExpiry(t).text}</Badge>
                  </LabelRow>
                }
                right={
                  <Button variant="ghost" size="icon" aria-label={`Revoke ${t.name}`} onClick={() => setRevoking(t)}>
                    <TrashIcon size={14} />
                  </Button>
                }
              />
            ))
          ) : (
            <Row icon={KeyIcon} title="No keys yet" subtitle="Create one below." />
          )}
        </Group>
      </Section>

      <form
        noValidate
        onSubmit={async (e) => {
          e.preventDefault();
          if (!name.trim() || creating) return;
          setCreating(true);
          const r = await api.createApiToken({
            name: name.trim(),
            access,
            teamIds: team === "all" ? null : [team],
            expiresInDays: expiry === "never" ? null : (Number(expiry) as 30 | 90 | 365),
          });
          setCreating(false);
          if (!r) return;
          setFresh(r.token);
          setName("");
          toast({
            title: "API key created",
            description: "Copy it now. It isn't shown again.",
          });
        }}
      >
        <Section label="New key" icon={PlusCircleIcon}>
          <Group>
            <Row
              icon={TextAaIcon}
              title="Name"
              subtitle="What it's for."
              right={
                <Input
                  aria-label="Name"
                  className={FIELD}
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="GitHub Actions"
                  maxLength={60}
                />
              }
            />
            <Row
              icon={UsersThreeIcon}
              title="Teams"
              subtitle="Where the key works."
              right={
                <Select aria-label="Teams" className="w-56" value={team} onChange={(e) => setTeam(e.target.value)}>
                  <option value="all">All teams</option>
                  {s.teams.map((t) => (
                    <option key={t.id} value={t.id}>
                      {t.name}
                    </option>
                  ))}
                </Select>
              }
            />
            <Row
              icon={ShieldCheckIcon}
              title="Access"
              subtitle={<span className="whitespace-normal">{ACCESS.find((a) => a.value === access)!.hint}</span>}
              right={
                <Select
                  aria-label="Access"
                  className="w-56"
                  value={access}
                  onChange={(e) => setAccess(e.target.value as ApiKeyAccess)}
                >
                  {ACCESS.filter((a) => a.value !== "sandboxes" || sandboxes || access === "sandboxes").map((a) => (
                    <option key={a.value} value={a.value}>
                      {a.label}
                    </option>
                  ))}
                </Select>
              }
            />
            <Row
              icon={ClockIcon}
              title="Expires"
              subtitle={expiry === "never" ? "Works until you revoke it." : "Stops working after this long."}
              right={
                <Select
                  aria-label="Expires"
                  className="w-56"
                  value={expiry}
                  onChange={(e) => setExpiry(e.target.value as Expiry)}
                >
                  {EXPIRY.map((x) => (
                    <option key={x.value} value={x.value}>
                      {x.label}
                    </option>
                  ))}
                </Select>
              }
            />
          </Group>
          <div className="flex justify-end px-1 pt-1">
            <Button type="submit" size="sm" disabled={!name.trim() || creating}>
              {creating ? "Creating" : "Create key"}
            </Button>
          </div>
        </Section>
      </form>

      <Section label="Try it" icon={TerminalWindowIcon}>
        <Snippet value={example} />
        <Snippet value={cli} />
      </Section>

      <ConfirmDialog
        open={!!revoking}
        onClose={() => setRevoking(null)}
        title={`Revoke "${revoking?.name}"?`}
        description={`Revokes the API key ${revoking?.name ?? ""}. Anything using it loses access right away.`}
        confirmLabel="Revoke key"
        onConfirm={async () => {
          if (!revoking) return;
          if (await api.revokeApiToken(revoking.id))
            toast({ title: "API key revoked" });
          if (fresh) setFresh(null);
        }}
      />
    </>
  );
}

export function AssistantsPanel() {
  const s = usePyo();
  const [client, setClient] = useState<"claude" | "json">("claude");
  const [revoking, setRevoking] = useState<OAuthGrant | null>(null);
  const url = `${baseUrl(s.email?.publicUrl)}/api/mcp`;
  const snippet =
    client === "claude"
      ? `claude mcp add --transport http pyo ${url}`
      : JSON.stringify({ mcpServers: { pyo: { type: "http", url } } }, null, 2);

  return (
    <>
      <Panel
        title="Connect an assistant"
        actions={
          <Segmented
            label="Client"
            value={client}
            onChange={setClient}
            options={[
              { value: "claude", label: "Claude Code" },
              { value: "json", label: "Other clients" },
            ]}
          />
        }
        footer={
          <>
            Approve it in the browser.
          </>
        }
      >
        <div className="space-y-3 p-4">
          <div className="flex flex-wrap gap-2">
            <a href={cursorInstallLink(url)} className={buttonClass("secondary", "sm")}>
              Add to Cursor
            </a>
            <a href={vscodeInstallLink(url)} className={buttonClass("secondary", "sm")}>
              Add to VS Code
            </a>
          </div>
          <Snippet value={snippet} />
        </div>
      </Panel>

      <Panel title="Connected assistants">
        {s.oauthGrants.length ? (
          <ul className="list-rows">
            {s.oauthGrants.map((g) => (
              <li key={g.id} className="flex items-center gap-3 px-4 py-3">
                <PlugsConnectedIcon
                  size={15}
                  className="shrink-0 text-muted-foreground"
                />
                <div className="min-w-0 flex-1">
                  <p className="truncate text-[13px] font-medium">{g.client}</p>
                  <p className="mt-0.5 text-[12px] text-muted-foreground">
                    <LabelRow>
                      {ACCESS.find((a) => a.value === (g.access ?? "full"))
                        ?.label ?? "Full"}
                      <Badge>connected {timeAgo(g.createdAt)}</Badge>
                      <Badge>
                        {g.lastUsedAt
                          ? `used ${timeAgo(g.lastUsedAt)}`
                          : "not used yet"}
                      </Badge>
                    </LabelRow>
                  </p>
                </div>
                <Button
                  variant="ghost"
                  size="sm"
                  onClick={() => setRevoking(g)}
                >
                  Disconnect
                </Button>
              </li>
            ))}
          </ul>
        ) : (
          <p className="px-4 py-6 text-center text-[13px] text-muted-foreground">
            None yet. Assistants you approve show up here.
          </p>
        )}

        <ConfirmDialog
          open={!!revoking}
          onClose={() => setRevoking(null)}
          title={`Disconnect ${revoking?.client}?`}
          description={`Removes the access of ${revoking?.client ?? ""} to Pyo. It loses access right away.`}
          confirmLabel="Disconnect"
          onConfirm={async () => {
            if (!revoking) return;
            if (await api.revokeOauthGrant(revoking.id))
              toast({ title: `${revoking.client} disconnected` });
          }}
        />
      </Panel>
    </>
  );
}

/** "create_service" → "Create service" */
const toolLabel = (t: string) =>
  (t.charAt(0).toUpperCase() + t.slice(1)).replaceAll("_", " ");

/** What a call was about, in words: the service, deployment or name it named. */
function callTarget(
  s: ReturnType<typeof usePyo>,
  args: Record<string, unknown>,
) {
  const str = (k: string) =>
    typeof args[k] === "string" ? (args[k] as string) : "";
  const id = str("service_id");
  const app = id && s.services.find((a) => a.id === id);
  const parts: [text: string, mono: boolean][] = [
    [app ? app.name : id, !app],
    [str("deployment_id"), true],
    [str("name"), false],
    [str("image"), true],
    [str("hostname"), true],
    [typeof args.replicas === "number" ? `${args.replicas} replicas` : "", false],
  ];
  return parts.filter(([text]) => text);
}

/** What assistants did over MCP, newest first. */
export function McpActivityPanel() {
  const s = usePyo();
  const [calls, setCalls] = useState<McpCall[] | null>(null);
  useEffect(() => {
    let live = true;
    const load = () =>
      fetchMcpCalls()
        .then((r) => live && setCalls(r.calls))
        .catch(() => live && setCalls((c) => c ?? []));
    void load();
    const t = setInterval(load, 10_000);
    return () => {
      live = false;
      clearInterval(t);
    };
  }, []);

  return (
    <Panel title="Activity">
      {calls === null ? (
        <p className="px-4 py-6 text-center text-[13px] text-muted-foreground">
          Loading…
        </p>
      ) : calls.length ? (
        <ul className="list-rows">
          {calls.map((c) => {
            const target = callTarget(s, c.args);
            return (
              <li key={c.id} className="flex items-start gap-3 px-4 py-2.5">
                {c.ok ? (
                  <CheckCircleIcon
                    size={15}
                    weight="fill"
                    className="mt-0.5 shrink-0 text-success"
                    aria-label="Succeeded"
                  />
                ) : (
                  <XCircleIcon
                    size={15}
                    weight="fill"
                    className="mt-0.5 shrink-0 text-destructive"
                    aria-label="Failed"
                  />
                )}
                <div className="min-w-0 flex-1">
                  <p className="text-[13px]">
                    <LabelRow>
                      <span className="font-medium">{toolLabel(c.tool)}</span>
                      {target.map(([text, mono], i) => (
                        <Badge key={i} mono={mono}>
                          {text}
                        </Badge>
                      ))}
                    </LabelRow>
                  </p>
                  {c.error ? (
                    <p className="mt-0.5 text-[12px] text-destructive">
                      {c.error}
                    </p>
                  ) : null}
                </div>
                <span className="shrink-0 text-right text-[12px] text-muted-foreground">
                  <LabelRow className="justify-end">
                    {c.client}
                    <Badge>{timeAgo(c.createdAt)}</Badge>
                  </LabelRow>
                  <span className="block font-mono text-[11px] text-muted-foreground/70">
                    {c.durationMs < 1000
                      ? `${c.durationMs} ms`
                      : `${(c.durationMs / 1000).toFixed(1)} s`}
                  </span>
                </span>
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="px-4 py-6 text-center text-[13px] text-muted-foreground">
          No calls yet. What your assistants do shows up here.
        </p>
      )}
    </Panel>
  );
}
