// The Add sandbox server form: its checks, and when it asks Pyo for a
// command or takes its server back.
// bun test scripts/sandbox-server-draft.test.ts
import { expect, test } from "bun:test";
import {
  draftAsks,
  draftCurrent,
  draftSession,
  draftWaiting,
  edgeDomainError,
  edgeDomainOf,
  freeServerName,
  minutesLeft,
  serverNameError,
  takenBackOnLeave,
} from "../src/lib/pyo/sandboxServerDraft";

test("a new server starts on the first free sandbox-<n>", () => {
  expect(freeServerName([])).toBe("sandbox-1");
  expect(freeServerName(["sandbox-1"])).toBe("sandbox-2");
  // One was removed: the count would name it after a server that's there.
  expect(freeServerName(["sandbox-2", "gpu"])).toBe("sandbox-3");
  expect(freeServerName(["gpu"])).toBe("sandbox-2");
});

test("a server's name is a DNS label no other server of the team has", () => {
  expect(serverNameError("sbx-1", [])).toBe("");
  expect(serverNameError("sbx-1", ["sbx-2"])).toBe("");
  expect(serverNameError("sbx-1", ["sbx-1"])).toBe("A sandbox server has this name.");
  for (const bad of ["", "Sbx", "sbx_1", "-sbx", "sbx-", "a".repeat(64)])
    expect(serverNameError(bad, [])).toBe("Lowercase letters, digits and dashes.");
});

test("an edge domain is optional, and a domain when given", () => {
  expect(edgeDomainOf("  sbx.example.com. ")).toBe("sbx.example.com");
  expect(edgeDomainOf("")).toBe("");
  expect(edgeDomainError("")).toBe("");
  expect(edgeDomainError("sbx.example.com")).toBe("");
  for (const bad of ["sbx", "sbx.", "*.example.com", "sbx example.com", "https://sbx.example.com"])
    expect(edgeDomainError(bad)).toBe("A domain, like sbx.example.com.");
});

test("the command area says which field to fix", () => {
  expect(draftWaiting("", "")).toBe(undefined);
  expect(draftWaiting("Lowercase letters, digits and dashes.", "")).toBe("Fix the name to get the command.");
  expect(draftWaiting("", "A domain, like sbx.example.com.")).toBe("Fix the edge domain to get the command.");
  // The name is first on the form.
  expect(draftWaiting("x", "y")).toBe("Fix the name to get the command.");
});

test("nothing is asked while the form is hidden, wrong, or its server joined", () => {
  const ok = { shown: true, nameError: "", edgeError: "", joined: false };
  expect(draftAsks(ok)).toBe(true);
  // Mounted but not on screen: another way to add a server is picked.
  expect(draftAsks({ ...ok, shown: false })).toBe(false);
  expect(draftAsks({ ...ok, nameError: "A sandbox server has this name." })).toBe(false);
  expect(draftAsks({ ...ok, edgeError: "A domain, like sbx.example.com." })).toBe(false);
  expect(draftAsks({ ...ok, joined: true })).toBe(false);
});

test("a command that still fits the form isn't replaced", () => {
  const now = 1_000_000;
  const draft = { name: "sbx-1", edgeDomain: "", round: 0, expiresAt: now + 60_000 };
  const want = { name: "sbx-1", edgeDomain: "", round: 0 };
  // Typed away and back: asking again would kill the code on screen.
  expect(draftCurrent(draft, want, now)).toBe(true);
  expect(draftCurrent(null, want, now)).toBe(false);
  expect(draftCurrent(draft, { ...want, name: "sbx-2" }, now)).toBe(false);
  expect(draftCurrent(draft, { ...want, edgeDomain: "sbx.example.com" }, now)).toBe(false);
  // "Get a new command".
  expect(draftCurrent(draft, { ...want, round: 1 }, now)).toBe(false);
  // Its code ran out.
  expect(draftCurrent(draft, want, now + 60_000)).toBe(false);
});

test("leaving takes the server back unless it joined or was kept", () => {
  expect(takenBackOnLeave({ made: true, kept: false, joined: false })).toBe(true);
  // Nothing was made: nothing to take back.
  expect(takenBackOnLeave({ made: false, kept: false, joined: false })).toBe(false);
  // Finish later, or Cancel already took it back.
  expect(takenBackOnLeave({ made: true, kept: true, joined: false })).toBe(false);
  expect(takenBackOnLeave({ made: true, kept: false, joined: true })).toBe(false);
});

test("the countdown never says 0 minutes for a code that still works", () => {
  const now = 1_000_000;
  expect(minutesLeft(now + 15 * 60_000, now)).toBe(15);
  expect(minutesLeft(now + 61_000, now)).toBe(2);
  expect(minutesLeft(now + 1_000, now)).toBe(1);
  expect(minutesLeft(now - 1_000, now)).toBe(1);
});

// ── The server behind the form ─────────────────────────────────────────────

/** Pyo, as the form's server sees it: what was called, in order, and
 * answers that wait until the test lets them go. */
function pyo() {
  const calls: string[] = [];
  const waiting: { resolve: () => void; reject: (e: Error) => void }[] = [];
  const changes: (string | null)[] = [];
  const made: string[] = [];
  const takenBack: string[] = [];
  let n = 0;
  let now = 1_000_000;
  let held = false;
  const session = draftSession({
    newId: () => `sbs_${++n}`,
    ask: async (id, want) => {
      calls.push(`ask ${id} ${want.name}`);
      if (held) await new Promise<void>((resolve, reject) => waiting.push({ resolve, reject }));
      return { command: `run ${id} ${want.name} #${calls.length}`, expiresAt: now + 15 * 60_000, joinedAt: null };
    },
    discard: async (id) => {
      calls.push(`discard ${id}`);
    },
    keep: async (id) => {
      calls.push(`keep ${id}`);
    },
    now: () => now,
    onChange: (d) => changes.push(d ? d.command : null),
    onMade: (id) => made.push(id),
    onTakeBack: (id) => takenBack.push(id),
  });
  session.flags.shown = true;
  return {
    session,
    calls,
    changes,
    made,
    takenBack,
    /** Answers wait until `answer` or `fail`. */
    hold: () => {
      held = true;
    },
    answer: () => waiting.shift()?.resolve(),
    fail: (message: string) => waiting.shift()?.reject(new Error(message)),
    later: (ms: number) => {
      now += ms;
    },
  };
}

const want = (name: string, round = 0) => ({ name, edgeDomain: "", round });
/** Let what's queued run. */
const settle = () => new Promise((r) => setTimeout(r, 0));

test("the server is made once, then replaced under the same id as the form changes", async () => {
  const p = pyo();
  const first = await p.session.request(want("sbx-1"));
  expect("data" in first && first.data.id).toBe("sbs_1");
  const second = await p.session.request(want("sbx-2"));
  expect("data" in second && second.data).toMatchObject({ id: "sbs_1", name: "sbx-2" });
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "ask sbs_1 sbx-2"]);
  // Made once: the rename isn't another server.
  expect(p.made).toEqual(["sbs_1"]);
  expect(p.changes).toEqual(["run sbs_1 sbx-1 #1", "run sbs_1 sbx-2 #2"]);
});

test("typing away and back keeps the command, until its code runs out or a new one is asked for", async () => {
  const p = pyo();
  await p.session.request(want("sbx-1"));
  const again = await p.session.request(want("sbx-1"));
  expect("data" in again && again.data.command).toBe("run sbs_1 sbx-1 #1");
  expect(p.calls).toEqual(["ask sbs_1 sbx-1"]);
  // "Get a new command".
  await p.session.request(want("sbx-1", 1));
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "ask sbs_1 sbx-1"]);
  // Its code ran out: the next ask replaces it.
  p.later(16 * 60_000);
  await p.session.request(want("sbx-1", 1));
  expect(p.calls.length).toBe(3);
});

test("a refusal comes back as its message, and the next try uses the same id", async () => {
  const p = pyo();
  p.hold();
  const first = p.session.request(want("sbx-1"));
  await settle();
  p.fail("A sandbox server has that name already.");
  expect(await first).toEqual({ error: "A sandbox server has that name already." });
  expect(p.changes).toEqual([]);
  const second = p.session.request(want("sbx-2"));
  await settle();
  p.answer();
  expect(await second).toMatchObject({ data: { id: "sbs_1", name: "sbx-2" } });
  // The answer to the first may only have been lost: leaving takes that id back.
  expect(p.session.leaving()).toBe(true);
  expect(p.session.id()).toBe("sbs_1");
});

test("requests go one at a time, in order", async () => {
  const p = pyo();
  p.hold();
  const a = p.session.request(want("sbx-1"));
  const b = p.session.request(want("sbx-2"));
  await settle();
  expect(p.calls).toEqual(["ask sbs_1 sbx-1"]);
  p.answer();
  await a;
  await settle();
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "ask sbs_1 sbx-2"]);
  p.answer();
  expect(await b).toMatchObject({ data: { name: "sbx-2" } });
});

test("hiding the form takes the server back, and showing it again makes a new one after that", async () => {
  const p = pyo();
  await p.session.request(want("sbx-1"));
  // Hetzner is picked.
  p.session.flags.shown = false;
  expect(p.session.leaving()).toBe(true);
  const gone = p.session.takeBack();
  expect(p.changes.at(-1)).toBe(null);
  expect(p.takenBack).toEqual(["sbs_1"]);
  // Command line again, before Pyo answered the removal.
  p.session.flags.shown = true;
  const next = p.session.request(want("sbx-1"));
  await gone;
  expect(await next).toMatchObject({ data: { id: "sbs_2", name: "sbx-1" } });
  // The removal first, so the new server doesn't meet the old one's name.
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "discard sbs_1", "ask sbs_2 sbx-1"]);
  expect(p.made).toEqual(["sbs_1", "sbs_2"]);
});

test("a server whose answer comes after the form was hidden is removed, not shown", async () => {
  const p = pyo();
  p.hold();
  const first = p.session.request(want("sbx-1"));
  await settle();
  p.session.flags.shown = false;
  const gone = p.session.takeBack();
  p.answer();
  expect(await first).toEqual({ error: "" });
  await gone;
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "discard sbs_1"]);
  // Never the form's server: only the "none" from taking it back.
  expect(p.changes).toEqual([null]);
  expect(p.made).toEqual([]);
  expect(p.session.id()).toBe(null);
});

test("nothing is asked for a form that's hidden, gone, cancelled or kept", async () => {
  for (const flag of ["kept", "gone"] as const) {
    const p = pyo();
    p.session.flags[flag] = true;
    expect(await p.session.request(want("sbx-1"))).toEqual({ error: "" });
    expect(p.calls).toEqual([]);
  }
  const p = pyo();
  p.session.flags.shown = false;
  expect(await p.session.request(want("sbx-1"))).toEqual({ error: "" });
  expect(p.calls).toEqual([]);
  // Nothing was made, so nothing to take back.
  expect(p.session.leaving()).toBe(false);
  await p.session.takeBack();
  expect(p.calls).toEqual([]);
  expect(p.takenBack).toEqual([]);
});

test("Finish later and a server that joined are left alone on leaving", async () => {
  const kept = pyo();
  await kept.session.request(want("sbx-1"));
  await kept.session.keep();
  expect(kept.session.leaving()).toBe(false);
  // Pyo is told: its cleanup removes a draft that never joins.
  expect(kept.calls).toEqual(["ask sbs_1 sbx-1", "keep sbs_1"]);

  const joined = pyo();
  await joined.session.request(want("sbx-1"));
  joined.session.flags.joined = true;
  expect(joined.session.leaving()).toBe(false);
  // The id is still there for the pages that link to the server.
  expect(joined.session.id()).toBe("sbs_1");
});

test("Finish later waits for the request in flight, and asks nothing for a server that isn't there or joined", async () => {
  const p = pyo();
  p.hold();
  const first = p.session.request(want("sbx-1"));
  await settle();
  const kept = p.session.keep();
  p.answer();
  await first;
  await kept;
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "keep sbs_1"]);

  const none = pyo();
  await none.session.keep();
  expect(none.calls).toEqual([]);

  const joined = pyo();
  await joined.session.request(want("sbx-1"));
  joined.session.flags.joined = true;
  await joined.session.keep();
  expect(joined.calls).toEqual(["ask sbs_1 sbx-1"]);
});

test("Cancel waits for the request in flight, then removes its server", async () => {
  const p = pyo();
  p.hold();
  const first = p.session.request(want("sbx-1"));
  await settle();
  // As the hook's cancel does.
  const back = p.session.leaving();
  p.session.flags.kept = true;
  const gone = back ? p.session.takeBack() : Promise.resolve();
  // A change typed just before, whose turn comes after: not sent.
  const late = p.session.request(want("sbx-2"));
  p.answer();
  await first;
  await gone;
  expect(await late).toEqual({ error: "" });
  expect(p.calls).toEqual(["ask sbs_1 sbx-1", "discard sbs_1"]);
});
