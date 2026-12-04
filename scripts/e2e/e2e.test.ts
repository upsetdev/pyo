// The e2e runner's own logic, with fake machines and tests: no network,
// no VM, nothing installed (docs/e2e.md).

import { afterEach, describe, expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { sweep, sweepable } from "./machines";
import { isUnknownOp } from "./lib/api";
import { Cleanup } from "./lib/cleanup";
import { compareVersions, missingFeature } from "./lib/features";
import { parseHandshake } from "./lib/http";
import { isOurs, nameFor, runId, runOf } from "./lib/names";
import { installShUrl, isInstallable, isReleaseVersion, previousRelease } from "./lib/release";
import { markdown, summary, table, writeReport } from "./lib/report";
import { runTests, skipReason, type RunnerDeps } from "./lib/runner";
import { addSecret, clearSecrets, hide } from "./lib/secrets";
import { listTests, normalize, select } from "./lib/select";
import type { MachineSource, Pyo, Test, TestResult } from "./lib/types";
import { duration, Fatal, waitFor } from "./lib/wait";
import { parseArgs } from "./run";
import { SUITES } from "./suites";

afterEach(() => clearSecrets());

describe("selection", () => {
  const all = ["database/postgres", "deploy/image", "install/join", "install/single", "network/tls"];
  const suites = { smoke: ["install/single", "deploy"], big: ["smoke", "install", "network/tls"], loop: ["loop"] };

  test("a suite, in its order, with folders expanded", () => {
    expect(select(["smoke"], all, suites)).toEqual(["install/single", "deploy/image"]);
  });
  test("nested suites and folders, each test once", () => {
    expect(select(["big"], all, suites)).toEqual(["install/single", "deploy/image", "install/join", "network/tls"]);
  });
  test("a folder runs its tests sorted", () => {
    expect(select(["install"], all, suites)).toEqual(["install/join", "install/single"]);
  });
  test("files and paths name the same test", () => {
    for (const a of ["scripts/e2e/tests/deploy/image.ts", "tests/deploy/image.ts", "./tests/deploy/image.ts", "deploy/image"]) {
      expect(normalize(a)).toBe("deploy/image");
    }
    expect(select(["scripts/e2e/tests/install/", "deploy/image.ts"], all, suites)).toEqual(["install/join", "install/single", "deploy/image"]);
  });
  test("an unknown name says what there is", () => {
    expect(() => select(["nope"], all, suites)).toThrow(/"nope" isn't a suite, folder or test\. Suites: smoke, big, loop\. Folders: database, deploy, install, network\./);
    expect(() => select(["loop"], all, suites)).toThrow(/includes itself/);
    expect(() => select([], all, suites)).toThrow(/Name a suite/);
  });
  test("the real suites name real tests, and full has every test", () => {
    const real = listTests(join(import.meta.dir, "tests"));
    expect(real.length).toBeGreaterThanOrEqual(4);
    expect(select(["smoke"], real, SUITES)).toEqual(["install/single", "deploy/image", "network/tls", "database/postgres"]);
    expect([...select(["full"], real, SUITES)].sort()).toEqual(real);
  });
});

describe("names and sweep", () => {
  test("names carry the prefix and the run", () => {
    expect(nameFor("abc123", "Deploy/Image")).toBe("pyoe2e-abc123-deploy-image");
    expect(nameFor("abc123", "x".repeat(100)).length).toBeLessThanOrEqual(63);
    expect(() => nameFor("ABC", "x")).toThrow();
    expect(runId()).toMatch(/^[a-z0-9]{6}$/);
    expect(runOf("pyoe2e-abc123-pyo")).toBe("abc123");
  });
  test("only names of the form pyoe2e-<run>-<part> are ours", () => {
    for (const n of ["pyoe2e-abc123-pyo", "pyoe2e-abc123-deploy-image-1", "pyoe2e-000000-x"]) expect(isOurs(n)).toBe(true);
    for (const n of ["pyo", "my-server", "pyoe2e", "pyoe2e-abc123", "pyoe2e-abc123-", "pyoe2e-ABC123-pyo", "pyoe2e-abc12-pyo", "xpyoe2e-abc123-pyo", "zd-e2e-1", "ts-e2e-a", "pyoe2e-abc123-pyo; rm -rf /", " pyoe2e-abc123-pyo"]) {
      expect(isOurs(n)).toBe(false);
    }
    expect(isOurs("pyoe2e-abc123-pyo", "abc123")).toBe(true);
    expect(isOurs("pyoe2e-abc123-pyo", "zzz999")).toBe(false);
  });
  test("sweep removes ours and nothing else", async () => {
    const names = ["pyoe2e-abc123-pyo", "prod-db", "pyoe2e-zzz999-deploy-1", "zd-e2e-1", "pyoe2e-x"];
    expect(sweepable(names)).toEqual(["pyoe2e-abc123-pyo", "pyoe2e-zzz999-deploy-1"]);
    expect(sweepable(names, "abc123")).toEqual(["pyoe2e-abc123-pyo"]);
    const removed: string[] = [];
    const source = fakeSource({ list: async () => names, remove: async (n) => void removed.push(n) });
    const out = await sweep(source);
    expect(removed).toEqual(["pyoe2e-abc123-pyo", "pyoe2e-zzz999-deploy-1"]);
    expect(out.failed).toEqual([]);
  });
});

describe("waitFor", () => {
  const clock = () => {
    let t = 0;
    return { now: () => t, sleep: async (ms: number) => void (t += ms) };
  };
  test("returns the first value that isn't false", async () => {
    let n = 0;
    expect(await waitFor("n is 3", () => (++n === 3 ? "yes" : false), { timeoutMs: 60_000, everyMs: 1000, ...clock() })).toBe("yes");
  });
  test("says what it waited for, how long, and what it saw last", async () => {
    let n = 0;
    const p = waitFor(
      "the domain answers",
      () => {
        if (++n % 2) throw new Error("connection refused\nmore");
        return false;
      },
      { timeoutMs: 600_000, everyMs: 5000, ...clock() },
    );
    await expect(p).rejects.toThrow("Gave up after 10m00s waiting until the domain answers. Last check: ");
    let m = 0;
    await expect(
      waitFor("x", () => {
        m++;
        throw new Error("connection refused\nsecond line");
      }, { timeoutMs: 30_000, ...clock() }),
    ).rejects.toThrow("Gave up after 30s waiting until x. Last check: connection refused");
    expect(m).toBe(7);
  });
  test("a Fatal ends the wait at once", async () => {
    let n = 0;
    const p = waitFor("x", () => {
      n++;
      throw new Fatal("The deploy failed");
    }, { timeoutMs: 60_000, ...clock() });
    await expect(p).rejects.toThrow("The deploy failed");
    expect(n).toBe(1);
  });
  test("durations read plainly", () => {
    expect([duration(400), duration(12_000), duration(130_000), duration(3_720_000)]).toEqual(["0.4s", "12s", "2m10s", "1h02m"]);
  });
});

describe("cleanup", () => {
  test("last registered runs first, and every one runs after a failure", async () => {
    const order: string[] = [];
    const c = new Cleanup();
    c.add("a", () => order.push("a"));
    c.add("b", () => {
      order.push("b");
      throw new Error("b broke\ndetails");
    });
    c.add("c", async () => order.push("c"));
    expect(await c.run()).toEqual(["b: b broke"]);
    expect(order).toEqual(["c", "b", "a"]);
    expect(c.size).toBe(0);
  });
});

describe("runner", () => {
  test("skip reasons, in order of what's missing", () => {
    const d = deps();
    const t = (needs: Test["needs"]): Test => ({ name: "t", needs, run: async () => {} });
    expect(skipReason(t({}), d)).toBeNull();
    expect(skipReason(t({ source: "hetzner" }), d)).toBe("runs only with --machines hetzner");
    expect(skipReason(t({ publicMachines: true }), d)).toBe("needs machines with public addresses (--machines hetzner)");
    expect(skipReason(t({ env: ["A_SET", "B_UNSET", "C_UNSET"] }), d)).toBe("set B_UNSET and C_UNSET");
    expect(skipReason(t({ commands: ["docker", "nope"] }), d)).toBe("needs nope on this host");
    expect(skipReason(t({ features: ["gateway-hardening"] }), d)).toMatch(/^needs post-quantum key exchange .* no release has yet \(--with gateway-hardening turns it on\)$/);
    expect(skipReason(t({ features: ["gateway-hardening"] }), deps({ run: { ...deps().run, with: ["gateway-hardening"] } }))).toBeNull();
    expect(skipReason(t({ pyo: true }), deps({ sourceProblem: "multipass isn't installed on this host" }))).toBe("multipass isn't installed on this host");
    expect(skipReason(t({}), deps({ sourceProblem: "multipass isn't installed on this host" }))).toBeNull();
  });

  test("a failing test fails with its first line, and its cleanup still runs, last first", async () => {
    const order: string[] = [];
    const r = await runWith({
      "a/fails": {
        name: "fails",
        async run(ctx) {
          ctx.cleanup("first", () => void order.push("first"));
          ctx.cleanup("second", () => void order.push("second"));
          await ctx.step("works", () => {});
          await ctx.step("breaks", () => {
            throw new Error("https://x answered 502\nstack");
          });
        },
      },
    });
    expect(order).toEqual(["second", "first"]);
    expect(r[0].status).toBe("failed");
    expect(r[0].note).toBe("https://x answered 502");
    expect(r[0].steps.map((s) => `${s.name}:${s.status}`)).toEqual(["works:passed", "breaks:failed"]);
  });

  test("a cleanup that fails turns a passed test into a failed one", async () => {
    const r = await runWith({ "a/ok": { name: "ok", async run(ctx) { ctx.cleanup("delete project", () => { throw new Error("409 busy"); }); } } });
    expect(r[0].status).toBe("failed");
    expect(r[0].note).toBe("Cleanup failed: delete project: 409 busy");
  });

  test("skips: from needs, from ctx.skip, and per step", async () => {
    const r = await runWith({
      "a/env": { name: "env", needs: { env: ["NOT_SET"] }, run: async () => { throw new Error("must not run"); } },
      "a/self": { name: "self", run: async (ctx) => ctx.skip("no Tailscale key") },
      "a/step": {
        name: "step",
        async run(ctx) {
          await ctx.step("pq", () => { throw new Error("must not run"); }, { feature: "gateway-hardening" });
          await ctx.step("restart", () => { throw new Error("must not run"); }, { skipIf: "no restartDatabase op" });
          await ctx.step("plain", () => {});
        },
      },
    });
    expect(r.map((x) => [x.status, x.note])).toEqual([
      ["skipped", "set NOT_SET"],
      ["skipped", "no Tailscale key"],
      ["passed", undefined],
    ]);
    expect(r[2].steps.map((s) => s.status)).toEqual(["skipped", "skipped", "passed"]);
    expect(r[2].steps[1].note).toBe("no restartDatabase op");
  });

  test("machines: made per test, removed after it, kept with --keep", async () => {
    const made: string[] = [];
    const removed: string[] = [];
    const source = fakeSource({
      create: async (names) => (made.push(...names), names.map((n) => fakeMachine(n))),
      list: async () => made.filter((n) => !removed.includes(n)),
      remove: async (n) => void removed.push(n),
    });
    const t: Record<string, Test> = { "x/two": { name: "two", needs: { machines: 2 }, run: async (ctx) => expect(ctx.machines.length).toBe(2) } };
    const r = await runWith(t, { source });
    expect(r[0].status).toBe("passed");
    expect(made).toEqual([`pyoe2e-${RUN}-x-two-1`, `pyoe2e-${RUN}-x-two-2`]);
    expect(removed).toEqual([`pyoe2e-${RUN}-x-two-2`, `pyoe2e-${RUN}-x-two-1`]);
    removed.length = 0;
    made.length = 0;
    await runWith(t, { source, run: { ...deps().run, keep: true } });
    expect(removed).toEqual([]);
  });

  test("the shared Pyo: made once, released after its last user, and its failure fails who needs it", async () => {
    const events: string[] = [];
    const tests: Record<string, Test> = {
      "a/one": { name: "1", needs: { pyo: true }, run: async (ctx) => void events.push(`one:${ctx.pyo.version}`) },
      "a/two": { name: "2", needs: { pyo: true }, run: async () => void events.push("two") },
      "a/own": { name: "3", run: async () => void events.push("own") },
    };
    let made = 0;
    await runWith(tests, {
      sharedPyo: async () => (made++, { version: "0.52.0" } as Pyo),
      releasePyo: async () => void events.push("release"),
    });
    expect(made).toBe(2); // the fake isn't memoized: run.ts memoizes the real one
    expect(events).toEqual(["one:0.52.0", "two", "release", "own"]);

    const r = await runWith(tests, { sharedPyo: () => Promise.reject(new Error("install.sh failed (exit 1): no space left\nmore")) });
    expect(r.map((x) => x.status)).toEqual(["failed", "failed", "passed"]);
    expect(r[0].note).toBe("The shared Pyo didn't install: install.sh failed (exit 1): no space left");
  });

  test("a test file that doesn't load fails as its test", async () => {
    const r = await runWith({}, { load: async (id) => { throw new Error(`${id}.ts has no default export with run(ctx).`); } }, ["a/broken"]);
    expect(r[0].status).toBe("failed");
    expect(r[0].note).toBe("a/broken.ts has no default export with run(ctx).");
  });

  test("ctx.pyo throws for a test that didn't ask for it", async () => {
    const r = await runWith({ "a/x": { name: "x", run: async (ctx) => void ctx.pyo.url } });
    expect(r[0].note).toMatch(/didn't ask for the shared Pyo/);
  });

  test("secrets read through ctx.env never reach the log or the note", async () => {
    const r = await runWith(
      { "a/s": { name: "s", async run(ctx) { const k = ctx.env("A_SET", { secret: true }); ctx.log(`key ${k}`); throw new Error(`bad key ${k}`); } } },
      { env: { A_SET: "tskey-api-123456" } },
    );
    expect(r[0].note).toBe("bad key •••");
    expect(r[0].log.join("\n")).not.toContain("tskey-api-123456");
  });
});

describe("report", () => {
  const results: TestResult[] = [
    { id: "install/single", name: "Install", status: "passed", ms: 302_000, steps: [{ name: "dashboard", status: "passed", ms: 1200 }] },
    { id: "deploy/image", name: "Deploy", status: "failed", ms: 130_000, note: "failed requests of 400: expected at most 0, got 3\nat 12s", steps: [] },
    { id: "install/join", name: "Join", status: "skipped", ms: 0, note: "set PYO_E2E_TAILSCALE_TOKEN", steps: [] },
  ];
  const meta = { run: "abc123", version: "0.52.0", machines: "multipass", selection: ["smoke"], startedAt: "s", finishedAt: "f" };

  test("the terminal table: mark, test, time, first line of the note, counts", () => {
    expect(table(results)).toBe(
      [
        "✅ install/single   5m02s",
        "❌ deploy/image     2m10s  failed requests of 400: expected at most 0, got 3",
        "⏭️ install/join        0s  set PYO_E2E_TAILSCALE_TOKEN",
        "",
        "1 passed, 1 failed, 1 skipped",
      ].join("\n"),
    );
    expect(table(results, 30).split("\n")[1]).toBe("❌ deploy/image     2m10s  fai…");
  });
  test("Markdown and JSON files, with secrets hidden", () => {
    addSecret("pyo_secretkey_1");
    const withSecret = [...results, { id: "x/y", name: "y", status: "failed" as const, ms: 1, note: "a | b pyo_secretkey_1", steps: [] }];
    const md = markdown(meta, withSecret);
    expect(md).toContain("| ❌ | x/y | 0s | a \\| b ••• |");
    expect(md).toContain("- ✅ dashboard (1.2s)");
    expect(md).not.toContain("pyo_secretkey_1");
    const dir = mkdtempSync(join(tmpdir(), "pyoe2e-report-test-"));
    try {
      writeReport(dir, meta, withSecret.map((r) => ({ ...r, log: ["line pyo_secretkey_1"] })));
      const json = JSON.parse(readFileSync(join(dir, "report.json"), "utf8"));
      expect(json.counts).toEqual({ passed: 1, failed: 2, skipped: 1 });
      expect(json.results[0].log).toBeUndefined();
      expect(readFileSync(join(dir, "logs", "x-y.log"), "utf8")).toBe("line •••\n");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
    expect(summary(meta, results)).toBe("pyo-e2e smoke on Pyo 0.52.0 (multipass) failed: 1 passed, 1 failed, 1 skipped");
  });
  test("hide replaces every copy of a secret, and ignores short ones", () => {
    addSecret("abc");
    addSecret("longsecret");
    expect(hide("abc longsecret longsecret")).toBe("abc ••• •••");
  });
});

describe("versions, features and parsing", () => {
  test("versions compare by number", () => {
    expect(compareVersions("0.10.0", "0.9.9")).toBe(1);
    expect(compareVersions("v0.52.0", "0.52.0")).toBe(0);
    expect(compareVersions("0.51.3", "0.52.0")).toBe(-1);
    expect(isReleaseVersion("0.52.0")).toBe(true);
    expect(isReleaseVersion("0.52.0-rc.1")).toBe(false);
  });
  test("a release candidate installs from its GitHub pre-release", () => {
    expect(isInstallable("0.53.0-rc.4")).toBe(true);
    expect(isInstallable("0.53.0-beta.1")).toBe(false);
    expect(installShUrl("0.53.0")).toBe("https://pyo.dev/v/0.53.0/install.sh");
    expect(installShUrl("0.53.0-rc.4")).toBe("https://github.com/upsetdev/pyo/releases/download/v0.53.0-rc.4/install.sh");
  });
  test("a candidate's previous release is the last stable one before it", async () => {
    expect(await previousRelease("0.54.0-rc.1", ["0.54.0-rc.1", "0.53.1", "0.53.0", "0.53.0-rc.4"])).toBe("0.53.1");
  });
  test("the previous release skips candidates and newer ones", async () => {
    expect(await previousRelease("0.52.0", ["0.53.0", "0.52.0", "0.51.2", "0.52.0-rc.1", "0.9.0", "0.51.10"])).toBe("0.51.10");
    await expect(previousRelease("0.1.0", ["0.1.0"])).rejects.toThrow("There's no stable release before 0.1.0.");
  });
  test("a feature from a release", () => {
    const f = { since: "0.60.0", about: "x" };
    const { FEATURES } = require("./lib/features");
    FEATURES["test-feature"] = f;
    try {
      expect(missingFeature("test-feature", "0.59.9", [])).toBe("needs x, from Pyo 0.60.0 (this is 0.59.9)");
      expect(missingFeature("test-feature", "0.60.0", [])).toBeNull();
      expect(missingFeature("nope", "1.0.0", [])).toBe(`"nope" isn't in features.ts`);
    } finally {
      delete FEATURES["test-feature"];
    }
  });
  test("s_client -brief output, as OpenSSL 3.5 prints it", () => {
    const pq = "Connecting to 203.0.113.10\nCONNECTION ESTABLISHED\nProtocol version: TLSv1.3\nCiphersuite: TLS_AES_256_GCM_SHA384\nNegotiated TLS1.3 group: X25519MLKEM768\nDONE";
    expect(parseHandshake(0, pq)).toMatchObject({ ok: true, protocol: "TLSv1.3", group: "X25519MLKEM768" });
    const t12 = "CONNECTION ESTABLISHED\nProtocol version: TLSv1.2\nPeer Temp Key: X25519, 253 bits\nDONE";
    expect(parseHandshake(0, t12)).toMatchObject({ ok: true, protocol: "TLSv1.2", group: "X25519" });
    expect(parseHandshake(1, "40C7:error:0A000410:SSL routines:ssl3_read_bytes:ssl/tls alert handshake failure").ok).toBe(false);
  });
  test("an unknown op, in both of Pyo's wordings", () => {
    expect(isUnknownOp("restartDatabase", '"restartDatabase" isn\'t a value it takes.')).toBe(true);
    expect(isUnknownOp("restartDatabase", "There's no operation named restartDatabase.")).toBe(true);
    expect(isUnknownOp("restartDatabase", "Add the id field.")).toBe(false);
  });
  test("command line", () => {
    expect(parseArgs(["smoke", "deploy/image", "--version", "v0.52.0", "--keep", "--with", "gateway-hardening"])).toMatchObject({
      command: "run",
      selection: ["smoke", "deploy/image"],
      version: "0.52.0",
      machines: "multipass",
      keep: true,
      with: ["gateway-hardening"],
    });
    expect(parseArgs(["sweep", "--machines", "hetzner", "--run", "abc123", "--dry-run"])).toMatchObject({ command: "sweep", machines: "hetzner", run: "abc123", dryRun: true });
    expect(() => parseArgs(["smoke"])).toThrow(/Set --version/);
    expect(parseArgs(["smoke", "--version", "0.52.0-rc.1"])).toMatchObject({ version: "0.52.0-rc.1" });
    expect(() => parseArgs(["smoke", "--version", "0.52.0-beta.1"])).toThrow(/or a release candidate like/);
    expect(() => parseArgs(["smoke", "--version", "0.52.0", "--machines", "aws"])).toThrow(/--machines takes multipass, hetzner, sandbox/);
    expect(() => parseArgs(["smoke", "--version", "0.52.0", "--nope"])).toThrow(/Unknown option --nope/);
    expect(() => parseArgs(["sweep", "--run", "x"])).toThrow(/run id/);
    expect(() => parseArgs(["smoke", "--version"])).toThrow(/--version takes a value/);
  });
});

// ── Fakes ───────────────────────────────────────────────────────────────

const RUN = "abc123";

function fakeMachine(name: string) {
  return { name, address: "10.0.0.2", public: false, exec: async () => ({ code: 0, stdout: "", stderr: "" }), copy: async () => {} };
}

function fakeSource(over: Partial<MachineSource> = {}): MachineSource {
  return {
    kind: "multipass",
    public: false,
    unavailable: async () => null,
    create: async (names) => names.map(fakeMachine),
    destroy: async () => {},
    list: async () => [],
    remove: async () => {},
    ...over,
  };
}

function deps(over: Partial<RunnerDeps> = {}): RunnerDeps {
  return {
    run: { id: RUN, version: "0.52.0", repo: "/repo", keep: false, with: [], tmp: "/tmp/x" },
    source: fakeSource(),
    load: async () => {
      throw new Error("no test");
    },
    sharedPyo: async () => ({ version: "0.52.0" }) as Pyo,
    sourceProblem: null,
    env: { A_SET: "1" },
    have: (c) => c === "docker",
    print: () => {},
    ...over,
  };
}

function runWith(tests: Record<string, Test>, over: Partial<RunnerDeps> = {}, ids = Object.keys(tests)) {
  return runTests(ids, deps({ load: async (id) => tests[id], ...over }));
}
