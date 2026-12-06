// The CVEs checked and found not to apply are listed per scanned target,
// one Trivy YAML ignore file each in .trivyignore.d, named by the target's
// key (.github/scripts/trivy-ignore-file.sh, RELEASING.md: CVEs that don't
// apply). Each file must be one trivy-scan.sh finds for a target Pyo still
// scans, and each entry must say why.
import { expect, test } from "bun:test";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const dir = join(root, ".trivyignore.d");

function fileFor(key: string): string {
  const r = Bun.spawnSync([join(root, ".github/scripts/trivy-ignore-file.sh"), key]);
  expect(r.exitCode).toBe(0);
  return r.stdout.toString().trim();
}

test("a key's file is its name with every other character as _", () => {
  expect(fileFor("pyo/kv")).toBe(".trivyignore.d/pyo_kv.yaml");
  expect(fileFor("pyo/sandboxBase")).toBe(".trivyignore.d/pyo_sandboxBase.yaml");
  expect(fileFor("docker.io/valkey/valkey:8.1")).toBe(".trivyignore.d/docker.io_valkey_valkey_8.1.yaml");
  expect(fileFor("ghcr.io/cybozu-go/moco/mysqld_exporter:0.20.0.1")).toBe(
    ".trivyignore.d/ghcr.io_cybozu-go_moco_mysqld_exporter_0.20.0.1.yaml",
  );
  expect(fileFor("lockfiles")).toBe(".trivyignore.d/lockfiles.yaml");
  // Nothing outside the folder.
  expect(fileFor("../../etc/x")).toBe(".trivyignore.d/.._.._etc_x.yaml");
  expect(Bun.spawnSync([join(root, ".github/scripts/trivy-ignore-file.sh"), ""]).exitCode).not.toBe(0);
});

test("there's no ignore list for every target", () => {
  expect(existsSync(join(root, ".trivyignore"))).toBe(false);
  expect(existsSync(join(root, ".trivyignore.yaml"))).toBe(false);
});

/** The keys the scans give: Pyo's images, the pinned third-party ones, the lockfiles. */
function keys(): Set<string> {
  const out = new Set<string>(["lockfiles"]);
  const own = JSON.parse(readFileSync(join(root, "deploy/pyo-images.json"), "utf8")) as { images: { keys: string[] }[] };
  for (const i of own.images) for (const k of i.keys) out.add(`pyo/${k}`);
  // As security-scan.yml lists them: pinned by tag and digest.
  const pinned = /(?:docker\.io|ghcr\.io)\/[a-z0-9._/-]+:[A-Za-z0-9._-]+(?=@sha256:[0-9a-f]{64})/g;
  const files = (p: string): string[] =>
    statSync(p).isDirectory() ? readdirSync(p).flatMap((f) => files(join(p, f))) : [p];
  for (const p of [
    "deploy/mirrors.txt",
    "crates/pyo-proto/system",
    "deploy/images/postgres.Dockerfile",
    "crates/pyo-builder/src/source.rs",
  ]) {
    for (const f of files(join(root, p))) for (const m of readFileSync(f, "utf8").match(pinned) ?? []) out.add(m);
  }
  return out;
}

test("each file belongs to a target Pyo scans, and says why for each CVE", () => {
  const known = new Map([...keys()].map((k) => [fileFor(k).replace(".trivyignore.d/", ""), k]));
  for (const name of readdirSync(dir)) {
    const key = known.get(name);
    expect(key, `.trivyignore.d/${name} isn't the file of an image Pyo scans`).toBeDefined();
    const text = readFileSync(join(dir, name), "utf8");
    expect(text.startsWith(`# ${key}`), `${name}: the first line is "# ${key}"`).toBe(true);
    const doc = Bun.YAML.parse(text) as { vulnerabilities?: Record<string, unknown>[] };
    expect(Object.keys(doc)).toEqual(["vulnerabilities"]);
    expect(doc.vulnerabilities!.length).toBeGreaterThan(0);
    const seen = new Set<string>();
    for (const v of doc.vulnerabilities!) {
      expect(String(v.id)).toMatch(/^(CVE-\d{4}-\d+|GHSA-[a-z0-9-]+|GO-\d{4}-\d+)$/);
      expect(Object.keys(v).every((k) => ["id", "statement", "expired_at", "paths", "purls"].includes(k))).toBe(true);
      expect(String(v.statement ?? "").length, `${name}: ${v.id} says why`).toBeGreaterThan(20);
      if (v.expired_at !== undefined) {
        const at = v.expired_at instanceof Date ? v.expired_at.toISOString().slice(0, 10) : String(v.expired_at);
        expect(at).toMatch(/^\d{4}-\d{2}-\d{2}$/);
      }
      const one = JSON.stringify([v.id, v.paths ?? null, v.purls ?? null]);
      expect(seen.has(one), `${name}: ${v.id} is listed twice`).toBe(false);
      seen.add(one);
    }
  }
});
