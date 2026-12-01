// The Add sandbox server form's checks, and the server behind it, apart
// from React and the API (useSandboxServerDraft joins them). No imports, so
// dash/scripts tests them as they are.

/** RFC 1123 label, as format.ts has it. */
const DNS_LABEL = /^[a-z0-9]([-a-z0-9]{0,61}[a-z0-9])?$/;

/** What a sandbox server takes as its edge domain (pyo-server, sandbox.sh). */
export const EDGE_DOMAIN = /^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z][a-z0-9-]{0,62}$/;

/** The first free "sandbox-<n>". */
export function freeServerName(taken: string[]) {
  for (let i = taken.length + 1; ; i++) if (!taken.includes(`sandbox-${i}`)) return `sandbox-${i}`;
}

/** An edge domain as typed: trimmed, without the dot a full name may end in. */
export const edgeDomainOf = (typed: string) => typed.trim().replace(/\.$/, "");

/** What's wrong with a new server's name, or "". `taken`: the team's other servers' names. */
export function serverNameError(name: string, taken: string[]) {
  if (!DNS_LABEL.test(name)) return "Lowercase letters, digits and dashes.";
  return taken.includes(name) ? "A sandbox server has this name." : "";
}

/** What's wrong with an edge domain (`edgeDomainOf`), or "". None is fine. */
export const edgeDomainError = (domain: string) =>
  !domain || EDGE_DOMAIN.test(domain) ? "" : "A domain, like sbx.example.com.";

/** What the command area says while the fields can't make a command. */
export function draftWaiting(nameError: string, edgeError: string) {
  if (nameError) return "Fix the name to get the command.";
  return edgeError ? "Fix the edge domain to get the command." : undefined;
}

/** What a draft's command was made for. `round` counts "Get a new command". */
export type DraftInputs = { name: string; edgeDomain: string; round: number };

/**
 * Whether the draft's command still is the one for the form: same fields,
 * same round, and its code hasn't run out. Then nothing is asked. Asking
 * again would replace the code, and the command on screen would stop
 * working.
 */
export function draftCurrent(
  draft: (DraftInputs & { expiresAt: number }) | null,
  want: DraftInputs,
  now: number,
) {
  return (
    !!draft &&
    draft.name === want.name &&
    draft.edgeDomain === want.edgeDomain &&
    draft.round === want.round &&
    now < draft.expiresAt
  );
}

/** Whether the form asks for a command now. */
export function draftAsks(x: {
  /** The form is on screen, for someone who may add servers, with nothing blocking it. */
  shown: boolean;
  nameError: string;
  edgeError: string;
  /** The server joined: its command is used up. */
  joined: boolean;
}) {
  return x.shown && !x.nameError && !x.edgeError && !x.joined;
}

/**
 * Whether leaving takes the server back: one that was made, unless it
 * joined or the person chose Finish later. The API checks the join again,
 * for a server that joined a moment before.
 */
export function takenBackOnLeave(x: { made: boolean; kept: boolean; joined: boolean }) {
  return x.made && !x.kept && !x.joined;
}

/** The server behind the form: its id, its command, and what that was made for. */
export type DraftServer = DraftInputs & {
  id: string;
  command: string;
  expiresAt: number;
  joinedAt: number | null;
};

/** What the form gets for its fields: the server, or why not. "": nothing to say. */
export type DraftAnswer = { data: DraftServer } | { error: string };

/**
 * The server behind an add-server form, apart from React and the API: when
 * it's made, replaced and taken back. One call to Pyo at a time, in the
 * order they were asked, so a removal never overtakes the request that made
 * the server, and a new server never meets the old one's name.
 */
export function draftSession(io: {
  newId: () => string;
  /** Make the server, or replace it under its id. Throws with what Pyo said. */
  ask: (id: string, want: DraftInputs) => Promise<Pick<DraftServer, "command" | "expiresAt" | "joinedAt">>;
  /** Remove the server at Pyo if it never joined. Never throws. */
  discard: (id: string) => Promise<void>;
  /** Tell Pyo to keep the server: without it, Pyo's cleanup removes one that never joins. Never throws. */
  keep: (id: string) => Promise<void>;
  now: () => number;
  /** The server behind the form: made, replaced, or none (taken back). */
  onChange: (draft: DraftServer | null) => void;
  /** A server was made under a new id. */
  onMade: (id: string) => void;
  /** `id` is being taken back. `done` settles once Pyo has answered. */
  onTakeBack: (id: string, done: Promise<void>) => void;
}) {
  let draft: DraftServer | null = null;
  // The id a server may have at Pyo: set before the first request, so a
  // server whose answer got lost is still taken back.
  let id: string | null = null;
  let chain: Promise<unknown> = Promise.resolve();
  const flags = {
    /** The form is on screen. */
    shown: false,
    /** "Finish later", or Cancel: nothing more is asked or taken back. */
    kept: false,
    /** The form went away. */
    gone: false,
    /** The server joined: it's no longer the form's to replace or remove. */
    joined: false,
  };
  const leaving = () => takenBackOnLeave({ made: !!id, kept: flags.kept, joined: flags.joined });
  return {
    flags,
    /** The id to take back as the tab closes, or null. */
    id: () => id,
    /** Whether leaving now takes the server back. */
    leaving,
    /** "Finish later": nothing more is asked or taken back, and Pyo keeps the server, after what's in flight. */
    keep(): Promise<void> {
      flags.kept = true;
      const mine = id;
      if (!mine || flags.joined) return Promise.resolve();
      const done = chain.then(() => io.keep(mine));
      chain = done;
      return done;
    },
    /** Forget the server here, and remove it at Pyo after what's in flight. */
    takeBack(): Promise<void> {
      const was = id;
      id = null;
      draft = null;
      io.onChange(null);
      if (!was) return Promise.resolve();
      const done = chain.then(() => io.discard(was));
      chain = done;
      io.onTakeBack(was, done);
      return done;
    },
    /** The server for `want`, after what's in flight. */
    request(want: DraftInputs): Promise<DraftAnswer> {
      const next = chain.then(async (): Promise<DraftAnswer> => {
        // Left or hidden while this waited its turn.
        if (flags.kept || flags.gone || !flags.shown) return { error: "" };
        const had = draft;
        if (had && draftCurrent(had, want, io.now())) return { data: had };
        const mine = id ?? io.newId();
        id = mine;
        let made: DraftServer;
        try {
          made = { ...(await io.ask(mine, want)), id: mine, ...want };
        } catch (e) {
          return { error: e instanceof Error && e.message ? e.message : "That didn't work." };
        }
        // Taken back while the answer was on its way: its removal is next in line.
        if (id !== mine) return { error: "" };
        draft = made;
        io.onChange(made);
        if (!had) io.onMade(mine);
        return { data: made };
      });
      chain = next.catch(() => undefined);
      return next;
    },
  };
}

/** Minutes until a code runs out, never under one while it still works. */
export const minutesLeft = (expiresAt: number, now: number) => Math.max(1, Math.ceil((expiresAt - now) / 60_000));
