import { useEffect, useRef, useState } from "react";
import { useHosted } from "~/components/pyo/Managed";
import { newId } from "./format";
import { discardServerDraft, joiningOf, keepServerDraft, sandboxApi, type Joining } from "./sandbox";
import { draftAsks, draftSession, edgeDomainError, serverNameError, type DraftServer } from "./sandboxServerDraft";
import { dropSandboxServer, refresh, sandboxServersIn, usePyo } from "./store";
import { useLiveCommand } from "./useLiveCommand";

/** The server behind the form, with what its command was made for. */
export type SandboxServerDraft = DraftServer;

/**
 * The server once it joined with `j`'s command, or undefined while it
 * hasn't. On a hosted Pyo a server can be joined already (Reset access), so a
 * join counts once Pyo saw it waiting, or it joined again since.
 */
export function useJoined(j: Joining | null, again: boolean) {
  const s = usePyo();
  const server = j ? s.sandboxServers.find((x) => x.id === j.id) : undefined;
  const [waited, setWaited] = useState(false);
  useEffect(() => setWaited(false), [j?.command]);
  // After the reset above, so a new command for a server still waiting counts.
  useEffect(() => {
    if (server?.state === "joining") setWaited(true);
  }, [server?.state, j?.command]);
  if (!j || !server || server.state === "joining") return undefined;
  if (again && !waited && server.joinedAt === j.joinedAt) return undefined;
  return server;
}

/**
 * The sandbox server behind an add-server form. It's made as the form
 * shows (`shown`), with an id made here, and that gives its command. Edits
 * after that replace it under the same id: a new name, a new edge domain, a
 * new code. Hiding the form or leaving without `keep` takes it back, unless
 * it joined (the API checks that too).
 */
export function useSandboxServerDraft(name: string, edgeDomain: string, shown: boolean) {
  const s = usePyo();
  const hosted = useHosted();
  const teamId = s.currentTeamId;
  const [draft, setDraft] = useState<SandboxServerDraft | null>(null);
  // Every server this form made. The one behind it has the form's name, and
  // mustn't read as another server with that name.
  const [mine, setMine] = useState<string[]>([]);
  // "Get a new command" asks again with the same fields.
  const [round, setRound] = useState(0);
  // What a request needs as it's sent, which can be after this render.
  const at = useRef({ hosted, teamId });
  at.current = { hosted, teamId };
  const [session] = useState(() =>
    draftSession({
      newId: () => newId("sbs"),
      ask: async (id, want) => {
        const body = {
          id,
          teamId: at.current.teamId,
          name: want.name,
          ...(want.edgeDomain ? { edgeDomain: want.edgeDomain } : {}),
        };
        return joiningOf(
          at.current.hosted ? await sandboxApi.createJoinCode(body) : await sandboxApi.addServer(body),
          want.name,
        );
      },
      discard: discardServerDraft,
      keep: keepServerDraft,
      now: Date.now,
      onChange: setDraft,
      onMade: (id) => {
        setMine((ids) => [...ids, id]);
        void refresh().catch(() => undefined);
      },
      // Gone from every list at once, not a snapshot later.
      onTakeBack: dropSandboxServer,
    }),
  );
  session.flags.shown = shown;

  const joined = useJoined(draft, true);
  // Held once it joined: a server removed elsewhere isn't made again here.
  if (joined) session.flags.joined = true;

  useEffect(() => {
    // Set again on mount: React mounts twice in development.
    session.flags.gone = false;
    // The tab closes or goes elsewhere: nothing runs after this, so now.
    const closed = () => {
      const id = session.id();
      if (id && session.leaving()) void discardServerDraft(id);
    };
    window.addEventListener("pagehide", closed);
    return () => {
      window.removeEventListener("pagehide", closed);
      // Left for another page of the dashboard.
      session.flags.gone = true;
      if (session.leaving()) void session.takeBack();
    };
  }, [session]);

  // Hidden (another way to add a server was picked): the server goes too.
  useEffect(() => {
    if (!shown && session.leaving()) void session.takeBack();
  }, [shown, session]);

  const nameError = serverNameError(
    name,
    sandboxServersIn(s)
      .filter((x) => x.teamId === teamId && !mine.includes(x.id))
      .map((x) => x.name),
  );
  const edgeError = edgeDomainError(edgeDomain);

  const live = useLiveCommand<SandboxServerDraft>(
    `${round}|${name}|${edgeDomain}`,
    // Nothing until the API says whether Pyo is hosted: the two add differently.
    hosted !== undefined && draftAsks({ shown, nameError, edgeError, joined: session.flags.joined }),
    () => session.request({ name, edgeDomain, round }),
  );

  return {
    nameError,
    edgeError,
    draft,
    /** The server, once its command ran there. */
    joined,
    live,
    /** A new command for the same fields, after the code ran out. */
    again: () => setRound((n) => n + 1),
    /** Keep the server after leaving: "Finish later". */
    keep: () => {
      void session.keep();
    },
    /** Take the server back now and don't try again on leaving. */
    cancel: async () => {
      const back = session.leaving();
      session.flags.kept = true;
      if (back) await session.takeBack();
    },
  };
}
