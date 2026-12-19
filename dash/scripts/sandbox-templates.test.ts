// Pyo's built-in sandbox templates in the dashboard: how its image reads,
// that new sandboxes start on it, and the servers a new sandbox can go to.
// bun test scripts/sandbox-templates.test.ts
import { expect, test } from "bun:test";
import {
  addServerBlock,
  callError,
  defaultTemplate,
  desktopBlocked,
  DESKTOP_NEEDS_TAILSCALE,
  joinsWithoutTailscale,
  NEEDS_TAILSCALE,
  NEEDS_UPDATE,
  OFF_TAILNET,
  OFF_TEAM_TAILNET,
  offTailnet,
  SERVER_OFFLINE,
  PROXIED,
  desktopUrl,
  fieldsSwapped,
  freeLabel,
  gettingReady,
  imageParts,
  imageRepo,
  minSize,
  overallPercent,
  pyosFirst,
  serverProgress,
  serverRefusal,
  shortImage,
  tailnetUrl,
  templateImage,
  templateOs,
  templateProgress,
  templateStatus,
  usable,
} from "../src/lib/pyo/sandboxTemplates";

test("the new template form notices a swapped name and image", () => {
  expect(fieldsSwapped("other/sandbox-base", "sandbox-base")).toBe(true);
  expect(fieldsSwapped("node:22", "node")).toBe(true);
  expect(fieldsSwapped("node-22", "node:22")).toBe(false);
  expect(fieldsSwapped("base", "other/sandbox-base")).toBe(false);
  expect(fieldsSwapped("node:22", "")).toBe(false);
});

const base = {
  name: "base",
  state: "ready",
  builtin: true,
  source: {
    image:
      "ghcr.io/upsetdev/pyo-sandbox-images/base@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    os: "Ubuntu 24.04",
  },
};

test("base reads as what it runs and where it comes from", () => {
  expect(templateImage(base)).toBe("Ubuntu 24.04 · ghcr.io/upsetdev/pyo-sandbox-images/base");
  expect(templateImage({ ...base, source: { os: "Ubuntu 24.04" } })).toBe("Ubuntu 24.04");
  expect(templateImage({ source: { image: "node:22" } })).toBe("node:22");
  expect(templateImage({ source: null })).toBe("");
});

test("images lose their tag and digest, not a registry's port", () => {
  expect(imageRepo("ghcr.io/a/b:1@sha256:ab")).toBe("ghcr.io/a/b");
  expect(imageRepo("127.0.0.1:5005/pyo/x")).toBe("127.0.0.1:5005/pyo/x");
  expect(imageRepo("127.0.0.1:5005/pyo/x:dev")).toBe("127.0.0.1:5005/pyo/x");
});

test("new sandboxes start on base, which servers make on first use", () => {
  const node = { name: "node-22", state: "ready" };
  expect(defaultTemplate([node, base])).toBe("base");
  // Not on any server yet, or being made: still the default.
  expect(defaultTemplate([node, { ...base, state: "pending" }])).toBe("base");
  expect(defaultTemplate([{ ...base, state: "building" }])).toBe("base");
  // Pyo has no image for it yet.
  const none = { ...base, state: "unavailable" };
  expect(usable(none)).toBe(false);
  expect(defaultTemplate([node, none])).toBe("node-22");
  expect(defaultTemplate([none])).toBe("");
  // A team's template waits until it's built. One named base isn't Pyo's.
  expect(usable({ name: "node-22", state: "building" })).toBe(false);
  expect(defaultTemplate([node, { name: "base", state: "ready" }])).toBe("node-22");
});

test("base's status says it's ready to use", () => {
  expect(templateStatus(base)).toBe("Ready to use");
  expect(templateStatus({ ...base, state: "pending" })).toBe("Ready to use");
  expect(templateStatus({ ...base, state: "unavailable" })).toBe("Not available yet");
  expect(templateStatus({ name: "node-22", state: "pending" })).toBe("Pending");
  expect(gettingReady("base", "sandbox-1")).toBe("Getting base ready on sandbox-1…");
  expect(gettingReady("base", null)).toBe("Getting base ready…");
});

test("a server is offered with its room, or why it can't take the sandbox", () => {
  const GB = 1024 ** 3;
  const ok = {
    state: "ready",
    enabled: true,
    capability: { runtime: "firecracker", network: true },
    capacity: { memoryAvailable: 7.2 * GB, memoryReserved: GB },
  };
  expect(serverRefusal(ok, 2048, "internet")).toBe("");
  expect(freeLabel(6.2 * GB)).toBe("6.2 GB free");
  expect(freeLabel(512 * 1024 ** 2)).toBe("512 MB free");
  expect(serverRefusal(ok, 8192, "internet")).toBe("No room");
  expect(serverRefusal({ ...ok, state: "joining" }, 512, "none")).toBe("Setting up");
  expect(serverRefusal({ ...ok, state: "unreachable" }, 512, "none")).toBe("Not reachable");
  expect(serverRefusal({ ...ok, enabled: false }, 512, "none")).toBe("Turned off");
  const offline = { ...ok, capability: { runtime: "gvisor", network: false } };
  expect(serverRefusal(offline, 512, "internet")).toBe("No networking");
  expect(serverRefusal(offline, 512, "none")).toBe("");
  // Machine mode: Firecracker, on a daemon that knows it.
  expect(serverRefusal(ok, 2048, "internet", true)).toBe("Needs an update");
  expect(serverRefusal(offline, 512, "none", true)).toBe("No KVM");
  const machine = { ...ok, capability: { ...ok.capability, machine: true } };
  expect(serverRefusal(machine, 2048, "internet", true)).toBe("");
  expect(serverRefusal(machine, 8192, "internet", true)).toBe("No room");
});

const desktop = {
  name: "desktop",
  state: "ready",
  builtin: true,
  source: { image: "ghcr.io/upsetdev/pyo-sandbox-images/desktop@sha256:ab", os: "Ubuntu 24.04" },
};

test("desktop comes right after base, made on first use too", () => {
  const node = { name: "alpine", state: "ready" };
  expect(pyosFirst([node, desktop, base]).map((t) => t.name)).toEqual(["base", "desktop", "alpine"]);
  expect(defaultTemplate([desktop, base])).toBe("base");
  expect(usable({ ...desktop, state: "pending" })).toBe(true);
  expect(usable({ ...desktop, state: "unavailable" })).toBe(false);
  expect(templateStatus({ ...desktop, state: "pending" })).toBe("Ready to use");
  // One named desktop isn't Pyo's.
  expect(usable({ name: "desktop", state: "building" })).toBe(false);
  expect(templateImage(desktop)).toBe("Ubuntu 24.04 · ghcr.io/upsetdev/pyo-sandbox-images/desktop");
});

test("the template tooltip says what it runs and a short image", () => {
  expect(templateOs(base)).toBe("Ubuntu 24.04");
  expect(templateOs({ name: "base", builtin: true })).toBe("Ubuntu 24.04");
  expect(templateOs({ name: "node-22", source: { image: "node:22" } })).toBe("");
  const digest = `sha256:ad5c5976${"0".repeat(56)}`;
  expect(shortImage(`ghcr.io/upsetdev/pyo-sandbox-images/desktop@${digest}`)).toBe(
    "ghcr.io/upsetdev/pyo-sandbox-images/desktop@sha256:ad5c59760000…",
  );
  expect(shortImage("node:22")).toBe("node:22");
  expect(imageParts("ghcr.io/a/b:1@sha256:ab")).toEqual(["ghcr.io/", "a/", "b:", "1@", "sha256:", "ab"]);
  expect(imageParts("node")).toEqual(["node"]);
  expect(imageParts("")).toEqual([]);
});

test("the desktop needs room, and opens over HTTPS on the tailnet", () => {
  expect(minSize(desktop)).toEqual({ cpus: 2, memoryMib: 2048 });
  expect(minSize(base)).toBe(null);
  expect(minSize(undefined)).toBe(null);
  const url = new URL(desktopUrl("https://sandboxes.tail1234.ts.net/", "sbx_abc", "pyosbx1.x.y"));
  expect(url.origin + url.pathname).toBe("https://sandboxes.tail1234.ts.net/v1/sandboxes/sbx_abc/web/6080/vnc.html");
  expect(url.searchParams.get("pyo_token")).toBe("pyosbx1.x.y");
  expect(url.searchParams.get("autoconnect")).toBe("1");
  expect(url.searchParams.has("app")).toBe(false);
  expect(url.searchParams.has("name")).toBe(false);
  const chromium = new URL(desktopUrl("https://sandboxes.tail1234.ts.net", "sbx_abc", "t", { app: "chromium" }));
  expect(chromium.searchParams.get("app")).toBe("chromium");
  // The sandbox's name, for the tab's title.
  const named = new URL(desktopUrl("https://sandboxes.tail1234.ts.net", "sbx_abc", "t", { name: "my box" }));
  expect(named.searchParams.get("name")).toBe("my box");
  // The page finds its WebSocket beside it.
  expect(url.searchParams.has("path")).toBe(false);
});

test("the desktop waits for its server's name on the tailnet", () => {
  const ready = { outbound: true, tailnetName: "sbx-1.tail1234.ts.net" };
  expect(desktopBlocked(ready)).toBe(null);
  expect(desktopBlocked({ outbound: true, tailnetName: null })).toContain("isn't ready");
  expect(desktopBlocked()).toContain("isn't ready");
  // A server from before 0.52.0 takes no commands until it's updated.
  expect(desktopBlocked({ outbound: false, tailnetName: null })).toBe(NEEDS_UPDATE);
  expect(NEEDS_UPDATE).toBe("This server needs an update. Press Update to reconnect it.");
});

test("a hosted Pyo's sandbox server answers browsers on its tailnet name", () => {
  expect(tailnetUrl({ outbound: true, tailnetName: "sbx-1.tail1234.ts.net" })).toBe("https://sbx-1.tail1234.ts.net:7443");
  expect(tailnetUrl({ outbound: true, tailnetName: null })).toBe(null);
  expect(tailnetUrl({ outbound: false, tailnetName: "sbx-1.tail1234.ts.net" })).toBe(null);
  expect(tailnetUrl(null)).toBe(null);
  // The desktop opens there as on Pyo's own name.
  expect(desktopUrl("https://sbx-1.tail1234.ts.net:7443", "sbx_1", "tok")).toMatch(
    /^https:\/\/sbx-1\.tail1234\.ts\.net:7443\/v1\/sandboxes\/sbx_1\/web\/6080\/vnc\.html\?/,
  );
});

test("a server making a template says how far it got", () => {
  const b = (phase: string | null, more = {}) => ({ state: "building", phase, imageBytes: 1000, ...more });
  expect(serverProgress({ state: "ready" })).toBe(null);
  expect(serverProgress(b("queued"))).toEqual({ label: "Waiting", percent: null });
  expect(serverProgress(b("pulling", { pulled: 0 }))).toEqual({ label: "Pulling 0%", percent: 0 });
  expect(serverProgress(b("pulling", { pulled: 425 }))).toEqual({ label: "Pulling 42%", percent: 42 });
  // Never 100 while it still runs.
  expect(serverProgress(b("pulling", { pulled: 1000 }))?.percent).toBe(99);
  // Before the manifest says the size: no end known.
  expect(serverProgress(b("pulling", { imageBytes: 0 }))).toEqual({ label: "Pulling", percent: null });
  expect(serverProgress(b("unpacking", { unpacked: 800 }))).toEqual({ label: "Unpacking 80%", percent: 80 });
  // A server too old to count what it unpacked.
  expect(serverProgress(b("unpacking", { unpacked: 0 }))).toEqual({ label: "Unpacking", percent: null });
  expect(serverProgress(b("snapshotting"))).toEqual({ label: "Starting", percent: null });
  expect(serverProgress(b(null))).toEqual({ label: "Starting", percent: null });
});

test("a template shows its slowest server", () => {
  const ready = { state: "ready" };
  const pulling = { state: "building", phase: "pulling", pulled: 300, imageBytes: 1000 };
  const pulling2 = { ...pulling, pulled: 700 };
  const unpacking = { state: "building", phase: "unpacking", unpacked: 100, imageBytes: 1000 };
  expect(templateProgress({ servers: [ready] })).toBe(null);
  expect(templateProgress({ servers: [] })).toBe(null);
  expect(templateProgress({ servers: [ready, unpacking] })).toEqual({ label: "Unpacking 10%", percent: 10, servers: 1 });
  expect(templateProgress({ servers: [unpacking, pulling2, pulling] })).toEqual({
    label: "Pulling 30%",
    percent: 30,
    servers: 3,
  });
  expect(templateProgress({ servers: [{ state: "building", phase: "queued" }, pulling] })?.label).toBe("Waiting");
});

test("the create button counts up over every step", () => {
  const b = (phase: string, more = {}) => ({ state: "building", phase, imageBytes: 1000, ...more });
  expect(overallPercent({ state: "ready" })).toBe(null);
  expect(overallPercent(b("queued"))).toBe(0);
  expect(overallPercent(b("pulling", { pulled: 500 }))).toBe(30);
  expect(overallPercent(b("unpacking", { unpacked: 500 }))).toBe(75);
  expect(overallPercent(b("unpacking", { unpacked: 0 }))).toBe(60);
  expect(overallPercent(b("snapshotting"))).toBe(90);
  expect(gettingReady("desktop", "sandbox-1", 42)).toBe("Getting desktop ready on sandbox-1… 42%");
});

test("adding a sandbox server: only Pyo's own server off Tailscale blocks it", () => {
  const block = (hosted: boolean, pyoTailnet: boolean, teamTailscale: boolean) =>
    addServerBlock({ hosted, pyoTailnet, teamTailscale });
  // Self-hosted, on Pyo's tailnet: the team's own Tailscale or Pyo's.
  expect(block(false, true, true)).toBe("");
  expect(block(false, true, false)).toBe("");
  // Self-hosted, the team has Tailscale but Pyo's server is off it.
  expect(block(false, false, true)).toBe("pyo");
  // No Tailscale at all: it joins without, so nothing blocks.
  expect(block(false, false, false)).toBe("");
  // A hosted Pyo never blocks, and never says "ask an installation admin".
  expect(block(true, false, true)).toBe("");
  expect(block(true, false, false)).toBe("");
  expect(block(true, true, false)).toBe("");
  expect(block(true, true, true)).toBe("");
});

test("a new sandbox server joins without Tailscale when there's none for it", () => {
  const without = (hosted: boolean, pyoTailnet: boolean, teamTailscale: boolean) =>
    joinsWithoutTailscale({ hosted, pyoTailnet, teamTailscale });
  // Self-hosted: neither the team's nor Pyo's own.
  expect(without(false, false, false)).toBe(true);
  expect(without(false, true, false)).toBe(false);
  expect(without(false, true, true)).toBe(false);
  // Blocked instead ("pyo"), so no line about joining without.
  expect(without(false, false, true)).toBe(false);
  // Hosted: the team's own only, whatever the hosted Pyo itself runs on.
  expect(without(true, false, false)).toBe(true);
  expect(without(true, true, false)).toBe(true);
  expect(without(true, false, true)).toBe(false);
  expect(without(true, true, true)).toBe(false);
});

test("a server without Tailscale has no tailnet address and no desktop", () => {
  const server = { outbound: true, proxied: true, tailnetName: null };
  expect(tailnetUrl(server)).toBe(null);
  expect(desktopBlocked(server)).toBe(NEEDS_TAILSCALE);
  // Never "needs an update" or "isn't ready yet": neither would come true.
  expect(desktopBlocked({ outbound: false, proxied: true, tailnetName: null })).toBe(NEEDS_TAILSCALE);
  // A name left over from when it was on the tailnet isn't called.
  expect(tailnetUrl({ outbound: true, proxied: true, tailnetName: "sbx-1.tail1234.ts.net" })).toBe(null);
  expect(tailnetUrl({ outbound: true, proxied: false, tailnetName: "sbx-1.tail1234.ts.net" })).toBe(
    "https://sbx-1.tail1234.ts.net:7443",
  );
});

test("a call that didn't get there: the tailnet, or the server through Pyo", () => {
  expect(offTailnet({ url: "https://pyo.example/api/sandbox-proxy", proxied: true })).toBe(SERVER_OFFLINE);
  expect(offTailnet({ url: "https://sbx-1.tail1234.ts.net:7443" })).toBe(OFF_TEAM_TAILNET);
  expect(offTailnet({ url: "https://sbx-1.tail1234.ts.net:7443", proxied: false })).toBe(OFF_TEAM_TAILNET);
  expect(offTailnet({ url: "http://100.64.0.1:7070" })).toBe(OFF_TAILNET);
  expect(offTailnet({ url: null })).toBe(OFF_TAILNET);
  expect(offTailnet(null)).toBe(OFF_TAILNET);
  // Nothing a person reads names how Pyo carries the call.
  for (const text of [SERVER_OFFLINE, PROXIED, NEEDS_TAILSCALE, DESKTOP_NEEDS_TAILSCALE])
    expect(text.toLowerCase()).not.toContain("relay");
});

test("a refused call says what the daemon or Pyo said", () => {
  // The daemon's shape, which Pyo also uses for a bad token.
  expect(callError({ type: "error", error: { code: "unauthorized", message: "The token ran out." } }, 401)).toBe(
    "The token ran out.",
  );
  // Pyo's own shape.
  expect(callError({ error: "The sandbox server didn't answer. Is it online?" }, 504)).toBe(
    "The sandbox server didn't answer. Is it online?",
  );
  expect(callError(null, 502)).toBe("The sandbox server answered 502.");
  expect(callError({ error: {} }, 500)).toBe("The sandbox server answered 500.");
  expect(callError({ error: "" }, 500)).toBe("The sandbox server answered 500.");
});
