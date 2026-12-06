import { expect, test } from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const root = new URL("..", import.meta.url).pathname;
const run = (cmd: string[]) => {
  const out = Bun.spawnSync(cmd, { cwd: root });
  return { code: out.exitCode, stdout: out.stdout.toString(), stderr: out.stderr.toString() };
};

// The images a release doesn't tag with its version: the pods that run
// them restart when the tag changes, so it follows the image alone, and a
// release builds them only when it changes.
test("geoip is tagged with its database's date, waf and MOCO's with a hash of their sources", () => {
  const all = run(["bash", "scripts/image-tags.sh"]);
  expect(all.code).toBe(0);
  const tags = Object.fromEntries(
    all.stdout
      .trim()
      .split("\n")
      .map((l) => l.split(" ")),
  );
  expect(Object.keys(tags).sort()).toEqual(["geoip", "mysql-backup", "mysql-operator", "waf"]);
  expect(tags.geoip).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  expect(tags.waf).toMatch(/^[0-9a-f]{16}$/);
  // MOCO's two come from one Dockerfile: one hash of deploy/images/moco.
  expect(tags["mysql-operator"]).toMatch(/^[0-9a-f]{16}$/);
  expect(tags["mysql-backup"]).toBe(tags["mysql-operator"]);
  const dockerfile = readFileSync(join(root, "deploy/images/geoip.Dockerfile"), "utf8");
  expect(dockerfile).toContain(`\nARG GEOIP_DATE=${tags.geoip}\n`);
  expect(run(["bash", "scripts/image-tags.sh", "waf"]).stdout.trim()).toBe(tags.waf);
  // Any other image is tagged with the version: it fails without one,
  // and prints the one it's given.
  expect(run(["bash", "scripts/image-tags.sh", "pyo"]).code).toBe(2);
  expect(run(["bash", "scripts/image-tags.sh", "pyo", "0.1.0"]).stdout.trim()).toBe("0.1.0");
  expect(run(["bash", "scripts/image-tags.sh", "postgres", "16-0.1.0"]).stdout.trim()).toBe("16-0.1.0");
  expect(run(["bash", "scripts/image-tags.sh", "waf", "0.1.0"]).stdout.trim()).toBe(tags.waf);
});

// The sandbox server's guest kernel isn't an image installs run, so the
// list leaves it out. Its tag follows guest-kernel.sh and firecracker.env,
// and sandbox.yml keeps it on ghcr.io by that tag.
test("the guest kernel is tagged with a hash of what it's built from", () => {
  const out = run(["bash", "scripts/image-tags.sh", "sandbox-kernel"]);
  expect(out.code).toBe(0);
  expect(out.stdout.trim()).toMatch(/^[0-9a-f]{16}$/);
  expect(run(["bash", "scripts/image-tags.sh"]).stdout).not.toContain("sandbox-kernel");
  const workflow = readFileSync(join(root, ".github/workflows/sandbox.yml"), "utf8");
  expect(workflow).toContain("scripts/image-tags.sh sandbox-kernel");
  // The script reads nothing else that changes the kernel.
  const script = readFileSync(join(root, "crates/pyo-sandbox/scripts/guest-kernel.sh"), "utf8");
  const sourced = [...script.matchAll(/^\. "\$here\/([^"]+)"$/gm)].map((m) => m[1]);
  expect(sourced).toEqual(["firecracker.env"]);
});

// Both Dockerfiles pin the same database, and every image they start from
// by digest: the WAF's tag is a hash of its Dockerfile, so an unpinned base
// would change the image without changing the tag.
test("the GeoIP databases and the base images are pinned", () => {
  const geoip = readFileSync(join(root, "deploy/images/geoip.Dockerfile"), "utf8");
  const pyo = readFileSync(join(root, "deploy/images/pyo.Dockerfile"), "utf8");
  const waf = readFileSync(join(root, "deploy/images/waf.Dockerfile"), "utf8");
  const arg = (text: string, name: string) => text.match(new RegExp(`^ARG ${name}=(\\S+)$`, "m"))?.[1];
  for (const name of ["GEOIP_DATE", "GEOIP_COMMIT"]) {
    expect(arg(geoip, name)).toBeTruthy();
    expect(arg(pyo, name)).toBe(arg(geoip, name));
  }
  expect(arg(geoip, "GEOIP_COMMIT")).toMatch(/^[0-9a-f]{40}$/);
  expect(arg(geoip, "GEOIP_COUNTRY_SHA256")).toMatch(/^[0-9a-f]{64}$/);
  expect(arg(pyo, "GEOIP_CITY_SHA256")).toMatch(/^[0-9a-f]{64}$/);
  for (const text of [geoip, pyo]) {
    expect(text).not.toContain("node-geolite2-redist/master");
    expect(text).toContain("ADD --checksum=sha256:${GEOIP_");
  }
  for (const text of [geoip, waf]) {
    const from = text.split("\n").filter((l) => l.startsWith("FROM ") && !l.startsWith("FROM scratch"));
    expect(from.length).toBeGreaterThan(0);
    for (const line of from) expect(line).toMatch(/^FROM \S+@sha256:[0-9a-f]{64}( AS \w+)?$/);
  }
});

// MOCO's Dockerfile starts from images pinned by digest and a commit of
// MOCO's checked by its id, so a hash of deploy/images/moco follows what
// the images are built from.
test("MOCO's Dockerfile pins what it builds from", () => {
  const moco = readFileSync(join(root, "deploy/images/moco/moco.Dockerfile"), "utf8");
  const arg = (name: string) => moco.match(new RegExp(`^ARG ${name}=(\\S+)$`, "m"))?.[1];
  for (const name of ["GOLANG", "UBUNTU", "MYSQL"]) expect(arg(name)).toMatch(/@sha256:[0-9a-f]{64}$/);
  expect(arg("MOCO_COMMIT")).toMatch(/^[0-9a-f]{40}$/);
  expect(moco).toContain('test "$(git rev-parse HEAD)" = "$MOCO_COMMIT"');
  for (const line of moco.split("\n").filter((l) => l.startsWith("FROM "))) {
    expect(line).toMatch(/^FROM --platform=\$\w+ (scratch|\$\{(GOLANG|UBUNTU|MYSQL)\}) AS \w+$/);
  }
});

test("release.json pins waf, geoip and MOCO's under their own tags", () => {
  const dir = mkdtempSync(join(tmpdir(), "pyo-image-tags-"));
  try {
    // Any Linux program for each architecture does as a verifier and a
    // pyo-server here.
    for (const [arch, machine] of [
      ["x86_64", 62],
      ["aarch64", 183],
    ] as const) {
      const elf = Buffer.alloc(128);
      elf.write("\x7fELF", "latin1");
      elf[4] = 2;
      elf[5] = 1;
      elf.writeUInt16LE(machine, 18);
      writeFileSync(join(dir, `pyo-verify-linux-${arch}`), elf);
      writeFileSync(join(dir, `pyo-server-linux-${arch}`), elf);
    }
    const version = readFileSync(join(root, "Cargo.toml"), "utf8").match(/^version = "(.+)"$/m)![1];
    const digest = `sha256:${"a".repeat(64)}`;
    const sum = "b".repeat(64);
    const images = ["pyo", "agent", "builder", "flows", "waf", "geoip", "db-controller", "kv", "static"];
    const others = ["mysql-operator", "mysql-backup", "postgres-16", "postgres-17", "postgres-18"];
    const out = run([
      "bun",
      "run",
      "scripts/release-manifest.ts",
      ...["--version", version, "--images", "ghcr.io/upsetdev"],
      ...[...images, ...others].flatMap((i) => [`--${i}`, digest]),
      ...["--agent-access", "0123456789abcdef"],
      ...["--database-pins", JSON.stringify({ mysql: `ghcr.io/example/mysql:8@sha256:${sum}` })],
      ...["x86_64", "aarch64"].flatMap((a) => [`--sandbox-${a}`, sum, `--sandbox-gvisor-${a}`, sum]),
      ...["--verifier", dir, "--server", dir, "--scripts", join(dir, "scripts")],
    ]);
    if (out.code !== 0) throw new Error(out.stderr);
    const release = JSON.parse(out.stdout);
    const tag = (image: string) => run(["bash", "scripts/image-tags.sh", image]).stdout.trim();
    expect(release.images.waf).toBe(`ghcr.io/upsetdev/pyo-waf:${tag("waf")}@${digest}`);
    expect(release.images.geoip).toBe(`ghcr.io/upsetdev/pyo-geoip:${tag("geoip")}@${digest}`);
    expect(release.images.mysqlOperator).toBe(`ghcr.io/upsetdev/pyo-mysql-operator:${tag("mysql-operator")}@${digest}`);
    expect(release.images.mysqlBackup).toBe(`ghcr.io/upsetdev/pyo-mysql-backup:${tag("mysql-backup")}@${digest}`);
    expect(release.images.pyo).toBe(`ghcr.io/upsetdev/pyo:${version}@${digest}`);
    expect(release.images.agent).toBe(`ghcr.io/upsetdev/pyo-agent:${version}@${digest}`);
    expect(release.images.postgres18).toBe(`ghcr.io/upsetdev/pyo-postgres:18-${version}@${digest}`);
    // pyo-server's sums, listed and on server.sh's pyo:server-pin lines.
    const serverSh = readFileSync(join(dir, "scripts", "server.sh"), "utf8");
    for (const arch of ["x86_64", "aarch64"]) {
      const s = release.server[`linux-${arch}`];
      expect(s).toMatch(/^[0-9a-f]{64}$/);
      expect(serverSh).toContain(`\nPYO_SERVER_SHA256_${arch.toUpperCase()}="${s}" # pyo:server-pin ${arch}\n`);
    }
    expect(release.mirrors["registry:3.1.3"]).toMatch(/^docker\.io\/library\/registry:3\.1\.3@sha256:[0-9a-f]{64}$/);
    // The manifests hand Pyo and its worker the same two references.
    const manifests = JSON.stringify(release.manifests);
    for (const [image, key] of [
      ["waf", "waf"],
      ["geoip", "geoip"],
      ["mysql-operator", "mysqlOperator"],
    ]) {
      const refs = manifests.match(new RegExp(`ghcr\\.io/upsetdev/pyo-${image}:[^"]+`, "g")) ?? [];
      expect(refs.length).toBeGreaterThan(0);
      expect(new Set(refs)).toEqual(new Set([release.images[key]]));
    }
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
