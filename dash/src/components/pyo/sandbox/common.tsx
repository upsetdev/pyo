import { CheckCircleIcon, CircleNotchIcon } from "@phosphor-icons/react";
import { useCanGoBack, useNavigate, useRouter } from "@tanstack/react-router";
import { useEffect, useState } from "react";
import { useHosted } from "~/components/pyo/Managed";
import { SetUpTailscaleLink, teamTailscale } from "~/components/pyo/Tailscale";
import { TailnetLockWait } from "~/components/pyo/TailnetLock";
import { AppLink } from "~/components/ui/AppLink";
import { LiveCommand } from "~/components/pyo/LiveCommand";
import { Badge, Dot } from "~/components/ui/Badge";
import { Button, ButtonLink } from "~/components/ui/Button";
import { Field, Input } from "~/components/ui/Field";
import { Callout, Panel } from "~/components/ui/Panel";
import { Tooltip } from "~/components/ui/Tooltip";
import { currentSlug } from "~/lib/pyo/paths";
import {
  NEEDS_TAILSCALE,
  OFF_TEAM_TAILNET,
  RUNTIME_LABEL,
  SANDBOX_STATE,
  SERVER_STATE,
  desktopBlocked,
  addServerBlock,
  gettingReady,
  joinsWithoutTailscale,
  reachable,
  sandboxApi,
  tailnetUrl,
  type Joining,
  type Sandbox,
  type SandboxServer,
  type SandboxState,
} from "~/lib/pyo/sandbox";
import { draftWaiting, edgeDomainOf, freeServerName, minutesLeft } from "~/lib/pyo/sandboxServerDraft";
import { roleIn, sandboxServersIn, usePyo } from "~/lib/pyo/store";
import { useQuery } from "~/lib/pyo/query";
import { useSandboxServerDraft } from "~/lib/pyo/useSandboxServerDraft";
import { toast } from "~/lib/pyo/toast";

/** The time, again every `ms`: for countdowns. */
export function useNow(ms = 15_000) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const t = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(t);
  }, [ms]);
  return now;
}

/** Whether this browser reaches each hosted Pyo sandbox server at `urls`
 * (asked again every 30 seconds). Missing while it asks. */
function useReach(urls: string[]) {
  const key = [...new Set(urls)].sort().join(" ");
  const [ok, setOk] = useState<Record<string, boolean>>({});
  useEffect(() => {
    if (!key) return;
    let live = true;
    const ask = () => {
      for (const u of key.split(" "))
        void reachable(u).then((v) => live && setOk((o) => (o[u] === v ? o : { ...o, [u]: v })));
    };
    ask();
    const t = setInterval(ask, 30_000);
    return () => {
      live = false;
      clearInterval(t);
    };
  }, [key]);
  return ok;
}

/**
 * Why each sandbox's desktop can't open, or null when it can. On a hosted Pyo
 * it opens on its server's tailnet name, so only from devices on the team's
 * tailnet: a browser that doesn't reach the server gets that note. On a
 * server without Tailscale it never opens, and the sandbox says so itself
 * (`proxied`), so the note is there as soon as the button is. `list`:
 * the sandboxes that show a desktop button.
 */
export function useDesktopNotes(list: Sandbox[]) {
  const s = usePyo();
  const serverOf = (x: Sandbox) => s.sandboxServers.find((v) => v.id === x.serverId);
  const ok = useReach(list.flatMap((x) => tailnetUrl(serverOf(x)) ?? []));
  return (x: Sandbox) => {
    if (x.proxied) return NEEDS_TAILSCALE;
    const server = serverOf(x);
    const url = tailnetUrl(server);
    return desktopBlocked(server) ?? (url && ok[url] === false ? OFF_TEAM_TAILNET : null);
  };
}

export function SandboxStatus({ state, sandbox }: { state: SandboxState; sandbox?: Sandbox }) {
  const st = SANDBOX_STATE[state];
  const label =
    state === "creating" && sandbox?.preparing ? gettingReady(sandbox.template, sandbox.server) : st.label;
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12.5px] ${st.tone === "danger" ? "text-destructive" : ""}`}>
      <Dot tone={st.tone} className="h-2 w-2" />
      {label}
    </span>
  );
}

/** Firecracker or gVisor, with the server's one line as its tooltip. */
export function RuntimeBadge({ server }: { server: SandboxServer }) {
  const runtime = server.capability?.runtime;
  if (!runtime) return null;
  const nested = runtime === "firecracker" && server.capability?.kvm === "nested";
  const badge = (
    <span className="inline-flex items-center gap-1.5">
      <Badge tone={runtime === "firecracker" ? "info" : runtime === "gvisor" ? "neutral" : "danger"}>
        {RUNTIME_LABEL[runtime]}
      </Badge>
      {nested ? <Badge>Nested</Badge> : null}
    </span>
  );
  return server.summary ? <Tooltip content={server.summary}>{badge}</Tooltip> : badge;
}

export function ServerState({ server }: { server: SandboxServer }) {
  const st = SERVER_STATE[server.state] ?? { label: server.state, tone: "neutral" as const };
  return (
    <span className={`inline-flex items-center gap-1.5 text-[12.5px] ${st.tone === "danger" ? "text-destructive" : "text-muted-foreground"}`}>
      <Dot tone={st.tone} className="h-2 w-2" />
      {st.label}
    </span>
  );
}

/** A server's capacity as parts: "4 CPU", "16 GB", "3 sandboxes". */
export function serverCapacity(x: SandboxServer) {
  const c = x.capability;
  const parts = [
    c?.cpus ? `${c.cpus} CPU` : "",
    c?.memory ? `${Math.round(c.memory / 1024 ** 3)} GB` : "",
    x.capacity?.diskFree ? `${Math.round(x.capacity.diskFree / 1024 ** 3)} GB disk free` : "",
    `${x.sandboxes} sandbox${x.sandboxes === 1 ? "" : "es"}`,
  ];
  return parts.filter(Boolean);
}

/** Memory the sandboxes may still take on the server, as a share of what they may take. */
export function serverUse(x: SandboxServer) {
  const c = x.capacity;
  if (!c?.memoryTotal) return null;
  const usable = Math.max(1, c.memoryTotal - c.memoryReserved);
  return { used: Math.min(usable, c.memoryCommitted), total: usable };
}

/** How Pyo's "set up Tailscale" errors start: the word Tailscale links to its card. */
const TAILSCALE = "Set up Tailscale";

/** Where a server stands with its join command: waiting for it to run, or joined. */
function JoinStatus({ joining, joined }: { joining: Joining; joined: SandboxServer | undefined }) {
  return (
    <div className="flex items-center gap-2 rounded-xl border border-frame-border bg-foreground/[0.04] px-3 py-2.5">
      {joined?.state === "ready" ? (
        <>
          <CheckCircleIcon size={16} weight="fill" className="text-success" />
          <span>
            <span className="font-medium">{joined.name}</span> is ready. {joined.summary}
          </span>
        </>
      ) : joined ? (
        <span className="text-destructive">{joined.error ?? joined.summary ?? "It can't run sandboxes."}</span>
      ) : (
        <>
          <CircleNotchIcon size={16} className="animate-spin text-muted-foreground" />
          <span className="text-muted-foreground">Waiting for {joining.name} to join…</span>
        </>
      )}
    </div>
  );
}

/** The command to run on the server, until it joins: works once, with a
 * countdown, then a new one a click away. */
export function JoinCommandView({
  joining,
  joined,
  hint,
  busy,
  onAgain,
  onDone,
}: {
  joining: Joining;
  joined: SandboxServer | undefined;
  hint: string;
  busy: boolean;
  onAgain: () => void;
  onDone?: () => void;
}) {
  // The code works for a while: the countdown ticks, and once it's out the
  // command is dead, so a new one is a click away.
  const now = useNow(joined ? 60_000 : 5_000);
  const expired = !joined && now >= joining.expiresAt;
  return (
    <div className="space-y-3 text-[13px]">
      <p className="text-muted-foreground">{hint}</p>
      {expired ? null : (
        <LiveCommand command={joining.command}>
          <p className="text-[12px] text-muted-foreground">
            Works once. Expires in {minutesLeft(joining.expiresAt, now)} min.
          </p>
        </LiveCommand>
      )}
      {expired ? (
        <div className="flex items-center gap-2 rounded-xl border border-frame-border bg-foreground/[0.04] px-3 py-2.5">
          <span className="text-muted-foreground">This command expired.</span>
          <Button size="xs" variant="secondary" className="ml-auto" disabled={busy} onClick={onAgain}>
            {busy ? "Getting…" : "Get a new command"}
          </Button>
        </div>
      ) : (
        <JoinStatus joining={joining} joined={joined} />
      )}
      {joined || expired ? null : <TailnetLockWait name={joining.name} />}
      {onDone ? (
        <div className="flex justify-end">
          <Button size="sm" variant="secondary" onClick={onDone}>
            {joined ? "Done" : "Close"}
          </Button>
        </div>
      ) : null}
    </div>
  );
}

/**
 * Add a sandbox server with one command: the name and edge domain, and
 * right under them the command, which follows the fields. The server is
 * made as the form shows (that gives its one-time code) and edits replace
 * it. Cancel, hiding the form (`shown`) or leaving takes it back, unless it
 * joined or Finish later kept it. It joins the tailnet when there's one,
 * then Pyo over HTTPS. With no Tailscale it joins with the code alone.
 *
 * `shown`: false while it's mounted but not on screen (another way to add a
 * server is picked, a closed dialog). Nothing is made then. `suggested`: the
 * name it starts on, when the page has picked one.
 */
export function AddSandboxServer({ shown = true, suggested }: { shown?: boolean; suggested?: string }) {
  const s = usePyo();
  const role = roleIn(s);
  const canManage = role === "owner" || role === "admin";
  const navigate = useNavigate();
  const router = useRouter();
  const canGoBack = useCanGoBack();
  // Picked once: the server this form makes mustn't move the suggestion on.
  const [name, setName] = useState(() => suggested ?? freeServerName(sandboxServersIn(s).map((x) => x.name)));
  const [edge, setEdge] = useState("");
  const [leaving, setLeaving] = useState(false);
  const hosted = useHosted();
  const tailscale = { hosted: !!hosted, pyoTailnet: !!s.tailscale, teamTailscale: !!teamTailscale(s) };
  const block = addServerBlock(tailscale);
  const { nameError, edgeError, draft, joined, live, again, keep, cancel } = useSandboxServerDraft(
    name,
    edgeDomainOf(edge),
    // Nothing is made until it's known which Pyo this is, and never behind a block.
    shown && canManage && hosted !== undefined && !block,
  );
  // The code works for a while: the countdown ticks, and once it's out the
  // command is dead, so a new one is a click away.
  const now = useNow(joined ? 60_000 : 5_000);

  // Wait for what decides the form: self-hosted or hosted.
  if (!shown || hosted === undefined) return null;

  if (!canManage)
    return (
      <Panel>
        <p className="p-5 text-[13px] text-muted-foreground">Ask a team owner or admin to add a sandbox server.</p>
      </Panel>
    );

  const invalid = draftWaiting(nameError, edgeError);
  const expired = !!draft && !joined && now >= draft.expiresAt;
  const error = live.error;
  const without = joinsWithoutTailscale(tailscale);
  const back = async () => {
    setLeaving(true);
    await cancel();
    if (canGoBack) router.history.back();
    else void navigate({ to: "/$team/sandboxes", params: { team: currentSlug() } });
  };

  return (
    <>
      <Panel>
        <div className="space-y-5 p-5">
          <div className="grid items-start gap-4 sm:grid-cols-2">
            <Field label="Name" error={joined ? undefined : nameError || undefined}>
              {(p) => (
                <Input
                  {...p}
                  mono
                  value={name}
                  disabled={!!joined}
                  onChange={(e) => setName(e.target.value.toLowerCase())}
                  autoFocus
                />
              )}
            </Field>
            <Field
              label="Edge domain"
              optional
              hint="Serves sandbox ports. Point its wildcard at the server."
              error={joined ? undefined : edgeError || undefined}
            >
              {(p) => (
                <Input
                  {...p}
                  mono
                  placeholder="sbx.example.com"
                  value={edge}
                  disabled={!!joined}
                  onChange={(e) => setEdge(e.target.value.toLowerCase())}
                />
              )}
            </Field>
          </div>
          {block === "pyo" ? (
            <Callout tone="warning">
              {s.user.isAdmin
                ? "Pyo's own server isn't on Tailscale yet. Set up Tailscale in the team that runs Pyo."
                : "Pyo's own server isn't on Tailscale yet. Ask an installation admin."}
            </Callout>
          ) : (
            <div className="space-y-2 text-[13px]">
              <p className="font-medium">{hosted ? "Run this on the server" : "Run this on the server as root"}</p>
              {without ? (
                <p className="text-[12px] text-muted-foreground">
                  Without Tailscale, the terminal and files go through Pyo. The desktop needs Tailscale.{" "}
                  <SetUpTailscaleLink />
                </p>
              ) : null}
              {/* Room for the command before it's there, so nothing under it moves when it comes. */}
              <div className="grid min-h-[150px]">
                <LiveCommand
                  command={invalid || expired ? undefined : draft?.command}
                  stale={live.stale}
                  waiting={
                    invalid ??
                    (expired ? (
                      <>
                        <span>This command expired.</span>
                        <Button size="xs" variant="secondary" className="ml-auto" disabled={live.stale} onClick={again}>
                          {live.stale ? "Getting…" : "Get a new command"}
                        </Button>
                      </>
                    ) : undefined)
                  }
                  error={
                    !error ? undefined : error.startsWith(TAILSCALE) ? (
                      <span>
                        Set up{" "}
                        <AppLink href="/integrations#tailscale" className="font-medium underline">
                          Tailscale
                        </AppLink>
                        {error.slice(TAILSCALE.length)}
                      </span>
                    ) : (
                      error
                    )
                  }
                >
                  {draft && !joined ? (
                    <p className="text-[12px] text-muted-foreground">
                      Works once. Expires in {minutesLeft(draft.expiresAt, now)} min.
                    </p>
                  ) : null}
                </LiveCommand>
              </div>
              {/* Its place is kept from the start, for the same reason. */}
              {draft && !expired ? (
                <JoinStatus joining={draft} joined={joined} />
              ) : (
                <div aria-hidden className="invisible">
                  <JoinStatus joining={{ id: "", name, command: "", expiresAt: 0, joinedAt: null }} joined={undefined} />
                </div>
              )}
              {!draft || joined || expired || without ? null : <TailnetLockWait name={draft.name} />}
            </div>
          )}
        </div>
      </Panel>
      {block ? null : (
        <div className="flex justify-end gap-2">
          {joined ? (
            <>
              <ButtonLink href={`/clusters#sandbox-server-${joined.id}`} variant="secondary" size="sm">
                View server
              </ButtonLink>
              {joined.state === "ready" ? (
                <ButtonLink href="/sandboxes/new" size="sm">
                  New sandbox
                </ButtonLink>
              ) : null}
            </>
          ) : (
            <>
              <Button variant="ghost" size="sm" disabled={leaving} onClick={() => void back()}>
                Cancel
              </Button>
              {/* There from the start, so Cancel doesn't move when the server is made. */}
              <ButtonLink
                href={draft ? `/clusters#sandbox-server-${draft.id}` : "/clusters"}
                variant="secondary"
                size="sm"
                onClick={keep}
                className={draft ? "" : "invisible"}
                aria-hidden={!draft}
                tabIndex={draft ? undefined : -1}
              >
                Finish later
              </ButtonLink>
            </>
          )}
        </div>
      )}
    </>
  );
}

export function useSandboxes(teamId: string) {
  return useQuery(`sandboxes:${teamId}`, () => sandboxApi.list(teamId, "all"), {
    refreshMs: 4000,
  });
}

/** Pause, resume or delete, with a toast either way. */
export async function act(what: "pause" | "resume" | "remove", x: Sandbox) {
  try {
    await sandboxApi[what](x.id);
    toast({
      title:
        what === "pause"
          ? `Paused ${x.name}`
          : what === "resume"
            ? `Resumed ${x.name}`
            : `Deleting ${x.name}`,
    });
    return true;
  } catch (e) {
    toast({ tone: "error", title: (e as Error).message });
    return false;
  }
}
