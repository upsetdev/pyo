import {
  ArrowClockwiseIcon,
  MagicWandIcon,
  TerminalIcon,
  TerminalWindowIcon,
} from "@phosphor-icons/react";
import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import {
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { siGnubash, siZsh } from "simple-icons";
import { BrandMark } from "~/components/pyo/common";
import { Button } from "~/components/ui/Button";
import { Select } from "~/components/ui/Field";
import { ZoomButton, Zoomable } from "~/components/ui/Zoom";
import type { Application } from "~/lib/pyo/types";

// A shell in one of the service's running replicas, over a WebSocket to the API
// (crates/pyo-api/src/terminal.rs). Keystrokes and output are binary
// frames; text frames are control messages.

type Frame =
  | { type: "ready"; pod: string }
  | { type: "error"; message: string }
  | { type: "exit" };
export type Phase =
  | { kind: "idle" }
  | { kind: "connecting" }
  | { kind: "open"; pod?: string }
  | { kind: "closed"; message: string; error?: boolean };

// ANSI colors per mode. Each one reads at 4.5:1 or more on the page
// background (#fff light, #000 dark), so "white" is a grey in light mode
// and "black" a grey in dark mode.
const LIGHT = {
  black: "#171717",
  red: "#c4161c",
  green: "#18794e",
  yellow: "#8a5a00",
  blue: "#0b57d0",
  magenta: "#9c27b0",
  cyan: "#0b6e83",
  white: "#6b6b6b",
  brightBlack: "#5c5c5c",
  brightRed: "#d42a2a",
  brightGreen: "#1a7f37",
  brightYellow: "#9a6700",
  brightBlue: "#1f6feb",
  brightMagenta: "#b0359f",
  brightCyan: "#0a7c8c",
  brightWhite: "#757575",
};
const DARK = {
  black: "#767676",
  red: "#f26b6b",
  green: "#4cc76f",
  yellow: "#e5b93e",
  blue: "#5b9cf6",
  magenta: "#c58af9",
  cyan: "#3cc4d6",
  white: "#d4d4d4",
  brightBlack: "#8f8f8f",
  brightRed: "#ff9a9a",
  brightGreen: "#7ee29b",
  brightYellow: "#f7d774",
  brightBlue: "#8ec0ff",
  brightMagenta: "#ddb3ff",
  brightCyan: "#7fe3f0",
  brightWhite: "#ffffff",
};

/** The app's theme colors, so the terminal matches light and dark mode. */
export function theme() {
  const root = document.documentElement;
  const css = getComputedStyle(root);
  const hsl = (name: string) => `hsl(${css.getPropertyValue(name).trim()})`;
  const light = root.dataset.theme
    ? root.dataset.theme === "light"
    : matchMedia("(prefers-color-scheme: light)").matches;
  return {
    ...(light ? LIGHT : DARK),
    background: hsl("--background"),
    foreground: hsl("--foreground"),
    cursor: hsl("--foreground"),
    selectionBackground: hsl("--accent"),
  };
}

// Auto starts bash when the image has it, else sh.
const SHELLS = [
  {
    value: "auto",
    label: "Auto",
    icon: (
      <MagicWandIcon size={14} className="shrink-0 text-muted-foreground" />
    ),
  },
  {
    value: "bash",
    label: "bash",
    icon: <BrandMark icon={siGnubash} size={14} />,
  },
  {
    value: "sh",
    label: "sh",
    icon: <TerminalIcon size={14} className="shrink-0 text-muted-foreground" />,
  },
  { value: "zsh", label: "zsh", icon: <BrandMark icon={siZsh} size={14} /> },
  {
    value: "ash",
    label: "ash",
    icon: <TerminalIcon size={14} className="shrink-0 text-muted-foreground" />,
  },
];

/** An xterm styled like the dashboard, not yet on the page. */
function newXterm() {
  const term = new Terminal({
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, monospace",
    fontSize: 12.5,
    lineHeight: 1.2,
    cursorBlink: true,
    theme: theme(),
    scrollback: 5000,
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  // Follow theme changes live: ThemeProvider sets data-theme on <html>, also
  // when the system theme flips while on "system".
  const watch = new MutationObserver(() => {
    term.options.theme = theme();
  });
  watch.observe(document.documentElement, { attributeFilter: ["data-theme"] });
  // An addon is disposed with the terminal, so the observer goes with it.
  term.loadAddon({ activate() {}, dispose: () => watch.disconnect() });
  return { term, fit };
}

// Terminal sessions live here, outside React, so a shell keeps running when
// its page closes. Opening the page again shows the same session with its
// scrollback. Reload or closing the tab still ends it, as the browser drops
// the socket.

/** A terminal closes after this many minutes without keystrokes or output. */
export const IDLE_MINUTES = 15;

/** What a session's connection gets to work with. */
export type Wire = {
  term: Terminal;
  setPhase: (p: Phase) => void;
  /** Ends the session with this message. Later calls do nothing. */
  end: (message: string, error?: boolean) => void;
};

/** A session's connection, as its page starts it. */
export type Link = {
  /** Send the terminal's size to the shell. */
  resize: () => void;
  /** Close the connection. Nothing reaches the terminal after it. */
  close: () => void;
};

type Session<P> = {
  /** What it started with, like the replica and shell. */
  picks: P;
  phase: Phase;
  subscribe: (cb: () => void) => () => void;
  /** Shows the terminal in `host`. Returns a function that takes it out. */
  attach: (host: HTMLElement) => () => void;
  /** Close the connection and free the terminal. */
  dispose: () => void;
};

const sessions = new Map<string, Session<unknown>>();

// Reload or closing the tab ends every live shell: ask first.
let warning = false;
function warnOnUnload() {
  if (warning) return;
  warning = true;
  window.addEventListener("beforeunload", (e) => {
    const live = [...sessions.values()].some(
      (s) => s.phase.kind === "open" || s.phase.kind === "connecting",
    );
    if (!live) return;
    e.preventDefault();
    e.returnValue = "";
  });
}

/** Starts a session under `key`, in place of the one there. */
function startSession<P>(
  key: string,
  picks: P,
  connect: (w: Wire) => Link,
): Session<P> {
  sessions.get(key)?.dispose();
  warnOnUnload();
  const { term, fit } = newXterm();
  // The terminal stays in this element, which moves into each page that
  // shows it.
  const el = document.createElement("div");
  el.className = "h-full w-full";
  const listeners = new Set<() => void>();
  let link: Link | null = null;
  let opened = false;
  let ended = false;
  let gone = false;
  let scrollTop = 0;

  const set = (p: Phase) => {
    s.phase = p;
    listeners.forEach((cb) => cb());
  };
  const end = (message: string, error = false) => {
    if (ended) return;
    ended = true;
    clearTimeout(timer);
    set({ kind: "closed", message, error });
    link?.close();
  };

  // Close after IDLE_MINUTES without keystrokes or output.
  const idle = IDLE_MINUTES * 60_000;
  let last = Date.now();
  const check = () => {
    const left = last + idle - Date.now();
    if (left > 0) timer = window.setTimeout(check, left);
    else end(`Closed after ${IDLE_MINUTES} minutes without activity.`);
  };
  let timer = window.setTimeout(check, idle);
  term.onData(() => (last = Date.now()));
  term.onWriteParsed(() => (last = Date.now()));

  const s: Session<P> = {
    picks,
    phase: { kind: "connecting" },
    subscribe: (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    attach: (host) => {
      host.appendChild(el);
      if (!opened) {
        opened = true;
        term.open(el);
      }
      // The browser resets the scroll bar while the terminal is off the
      // page. Put it back where the terminal shows it.
      const viewport = el.querySelector<HTMLElement>(".xterm-viewport");
      if (viewport) viewport.scrollTop = scrollTop;
      const resize = () => {
        if (gone || !el.isConnected) return;
        fit.fit();
        if (!ended) link?.resize();
      };
      resize();
      // Measure again once layout and fonts settle: measuring too early gives
      // too many columns, and long lines run off the edge instead of wrapping.
      const frame = requestAnimationFrame(resize);
      void document.fonts?.ready.then(resize);
      const ro = new ResizeObserver(resize);
      ro.observe(host);
      term.focus();
      return () => {
        cancelAnimationFrame(frame);
        ro.disconnect();
        scrollTop = viewport?.scrollTop ?? 0;
        el.remove();
        // An ended session is shown once more if it ended while away, then
        // let go.
        if (ended) s.dispose();
      };
    },
    dispose: () => {
      if (gone) return;
      gone = true;
      ended = true;
      clearTimeout(timer);
      link?.close();
      term.dispose();
      el.remove();
      if (sessions.get(key) === s) sessions.delete(key);
    },
  };
  sessions.set(key, s);
  link = connect({
    term,
    setPhase: (p) => !ended && set(p),
    end,
  });
  return s;
}

const IDLE: Phase = { kind: "idle" };

/**
 * The terminal session for `key` (a service or a sandbox), kept across page
 * changes. Render `host` while there's a session: the terminal goes in it.
 */
export function useSession<P>(key: string) {
  const host = useRef<HTMLDivElement>(null);
  const [session, setSession] = useState(
    () => (sessions.get(key) as Session<P> | undefined) ?? null,
  );
  const subscribe = useCallback(
    (cb: () => void) => session?.subscribe(cb) ?? (() => {}),
    [session],
  );
  const phase = useSyncExternalStore(subscribe, () => session?.phase ?? IDLE);
  useLayoutEffect(
    () => (session && host.current ? session.attach(host.current) : undefined),
    [session],
  );
  const start = (picks: P, connect: (w: Wire) => Link) =>
    setSession(startSession(key, picks, connect));
  return { host, session, phase, start };
}

type Picks = { replica: string; shell: string };

export function ServiceTerminal({ app }: { app: Application }) {
  const { host, session, phase, start } = useSession<Picks>(
    `service:${app.id}`,
  );
  const [replica, setReplica] = useState(session?.picks.replica ?? "");
  const [shell, setShell] = useState(session?.picks.shell ?? "auto");
  const [zoomed, setZoomed] = useState(false);
  const replicas = app.runtime.replicas ?? [];
  // A picked replica that's gone (replaced by a deploy) falls back to any.
  const target = replicas.some((r) => r.name === replica) ? replica : "";

  const open = (picks: Picks) =>
    start(picks, ({ term, setPhase, end }) => {
      const q = new URLSearchParams({
        shell: picks.shell,
        ...(picks.replica ? { replica: picks.replica } : {}),
      });
      const ws = new WebSocket(
        `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/api/v1/services/${encodeURIComponent(app.id)}/terminal?${q}`,
      );
      ws.binaryType = "arraybuffer";
      const enc = new TextEncoder();
      const resize = () => {
        if (ws.readyState === WebSocket.OPEN)
          ws.send(
            JSON.stringify({
              type: "resize",
              cols: term.cols,
              rows: term.rows,
            }),
          );
      };
      ws.onopen = resize;
      ws.onmessage = (e) => {
        if (typeof e.data !== "string")
          return term.write(new Uint8Array(e.data as ArrayBuffer));
        const f = JSON.parse(e.data) as Frame;
        if (f.type === "ready") {
          setPhase({ kind: "open", pod: f.pod });
          resize();
        } else if (f.type === "error") end(f.message, true);
        else if (f.type === "exit") end("The shell exited.");
      };
      ws.onclose = () => end("Disconnected.");
      term.onData(
        (d) => ws.readyState === WebSocket.OPEN && ws.send(enc.encode(d)),
      );
      return {
        resize,
        close: () => {
          ws.onmessage = null;
          ws.close();
        },
      };
    });
  // Changing either while connected starts a new session with it.
  const pick = (next: Partial<Picks>) => {
    const picks = { replica: target, shell, ...next };
    setReplica(picks.replica);
    setShell(picks.shell);
    if (session) open(picks);
  };

  const stopped = app.status === "stopped";
  return (
    // Esc belongs to the shell (vim, less), so it doesn't close full screen.
    <Zoomable
      zoomed={zoomed}
      onClose={() => setZoomed(false)}
      label="Terminal"
      closeOnEscape={false}
    >
      <div className={zoomed ? "flex min-h-0 flex-1 flex-col" : ""}>
        <div className="flex min-h-11 flex-wrap items-center gap-2 border-b border-border px-4 py-2 text-[12.5px]">
          <TerminalWindowIcon size={15} className="text-muted-foreground" />
          {phase.kind === "idle" ? (
            <span className="text-muted-foreground">
              A shell in one of {app.name}'s running replicas.
            </span>
          ) : phase.kind === "connecting" ? (
            <span className="text-muted-foreground">Connecting…</span>
          ) : phase.kind === "open" ? (
            <span>
              Connected to <span className="font-mono">{phase.pod}</span>
            </span>
          ) : (
            <span
              className={
                phase.error ? "text-destructive" : "text-muted-foreground"
              }
            >
              {phase.message}
            </span>
          )}
          <div className="ml-auto flex flex-wrap items-center gap-2">
            {replicas.length > 1 ? (
              <Select
                className="w-auto"
                aria-label="Replica"
                value={target}
                onChange={(e) => pick({ replica: e.target.value })}
              >
                <option value="">Any running replica</option>
                {replicas.map((r) => (
                  <option key={r.name} value={r.name} disabled={!r.ready}>
                    {r.name}
                    {r.server ? ` on ${r.server}` : ""}
                    {r.ready ? "" : " (not running)"}
                  </option>
                ))}
              </Select>
            ) : null}
            <Select
              className="w-auto"
              aria-label="Shell"
              value={shell}
              onChange={(e) => pick({ shell: e.target.value })}
            >
              {SHELLS.map((x) => (
                <option key={x.value} value={x.value}>
                  <span className="flex items-center gap-2">
                    {x.icon}
                    {x.label}
                  </span>
                </option>
              ))}
            </Select>
            {phase.kind === "closed" ? (
              <Button
                size="sm"
                variant="secondary"
                className="h-9"
                onClick={() => open({ replica: target, shell })}
              >
                <ArrowClockwiseIcon size={12} /> Reconnect
              </Button>
            ) : null}
            <ZoomButton zoomed={zoomed} onClick={() => setZoomed((z) => !z)} className="h-9 w-9" />
          </div>
        </div>
        {session ? (
          <div
            className={`${zoomed ? "min-h-0 flex-1" : "h-[60vh] min-h-[320px] border-x border-border"} bg-background px-3 py-2`}
          >
            <div ref={host} className="h-full w-full" />
          </div>
        ) : (
          <div
            className={`${zoomed ? "min-h-0 flex-1" : "h-[60vh] min-h-[320px] border-x border-border"} flex flex-col items-center justify-center gap-3 px-4 text-center`}
          >
            <p className="max-w-sm text-[13px] text-muted-foreground">
              {stopped
                ? "The service is stopped. Start it to open a terminal."
                : "Changes are lost on restart, except in volumes."}
            </p>
            <Button
              size="sm"
              disabled={stopped}
              onClick={() => open({ replica: target, shell })}
            >
              <TerminalWindowIcon size={14} /> Open terminal
            </Button>
          </div>
        )}
      </div>
    </Zoomable>
  );
}
