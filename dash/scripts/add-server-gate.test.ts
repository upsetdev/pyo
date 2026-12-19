// When an add-server form shows: always self-hosted, and on a hosted Pyo once
// the API says the team's plan covers a new server.
// bun test scripts/add-server-gate.test.ts
import { expect, test } from "bun:test";
import { addServerGate } from "../src/lib/pyo/addServerGate";

const yes = { allowed: true, message: null };
const no = { allowed: false, message: "Pay in Settings › Billing, then connect your server." };

test("self-hosted Pyo shows the form without asking", () => {
  expect(addServerGate(false, undefined, false)).toEqual({ kind: "open" });
});

test("nothing shows until it's known which Pyo this is and what the API says", () => {
  expect(addServerGate(undefined, undefined, false)).toEqual({ kind: "wait" });
  expect(addServerGate(undefined, yes, false)).toEqual({ kind: "wait" });
  expect(addServerGate(true, undefined, false)).toEqual({ kind: "wait" });
});

test("A hosted Pyo shows the form when the plan covers a new server", () => {
  expect(addServerGate(true, yes, false)).toEqual({ kind: "open" });
});

test("A hosted Pyo shows the plan's reason instead of the form", () => {
  expect(addServerGate(true, no, false)).toEqual({ kind: "refused", message: no.message });
  expect(addServerGate(true, { allowed: false, message: null }, false)).toEqual({
    kind: "refused",
    message: "This team can't add a server now. See Settings › Billing.",
  });
});

test("asking failed: the form shows, and the API still refuses with its reason", () => {
  expect(addServerGate(true, "failed", false)).toEqual({ kind: "open" });
});

test("a form that showed stays", () => {
  expect(addServerGate(true, no, true)).toEqual({ kind: "open" });
  expect(addServerGate(true, undefined, true)).toEqual({ kind: "open" });
});
