// Pyo's own images have one list, deploy/pyo-images.json. The release
// workflow's matrix names them too: each built image's flat name and old
// nested name must be the list's.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const list = JSON.parse(readFileSync(join(root, "deploy/pyo-images.json"), "utf8"));
type Own = { name: string; placeholder?: string; keys: string[]; builtBy?: string };
const own: Own[] = list.images;

test("every name is flat, under ghcr.io/upsetdev and docker.io/upsetdev", () => {
  expect(list.registries).toEqual(["ghcr.io/upsetdev", "docker.io/upsetdev"]);
  expect(list.old.prefix).toBe("ghcr.io/upsetdev/pyo");
  expect(list.old.until).toMatch(/^\d{4}-\d{2}-\d{2}$/);
  for (const i of own) {
    expect(i.name).toMatch(/^pyo(-[a-z]+(-[a-z]+)*)?$/);
    if (i.placeholder) expect(i.name).toBe(i.placeholder === "pyo" ? "pyo" : `pyo-${i.placeholder}`);
    expect(i.keys.length).toBeGreaterThan(0);
  }
  expect(new Set(own.map((i) => i.name)).size).toBe(own.length);
});

test("release.yml builds each image the list has, under its flat name", () => {
  const workflow = Bun.YAML.parse(readFileSync(join(root, ".github/workflows/release.yml"), "utf8")) as {
    jobs: { images: { strategy: { matrix: { include: { image: string; name: string; repo?: string }[] } } } };
  };
  const built = workflow.jobs.images.strategy.matrix.include;
  const fromWorkflow = new Map<string, Set<string>>();
  for (const b of built) {
    const old = b.repo ?? b.image;
    expect(b.name).toBe(old === "pyo" ? "pyo" : `pyo-${old}`);
    fromWorkflow.set(b.name, (fromWorkflow.get(b.name) ?? new Set()).add(old));
  }
  const fromList = own.filter((i) => !i.builtBy);
  expect([...fromWorkflow.keys()].sort()).toEqual(fromList.map((i) => i.name).sort());
  for (const i of fromList) expect([...fromWorkflow.get(i.name)!]).toEqual([i.placeholder!]);
  // One Postgres image per key.
  const postgres = own.find((i) => i.placeholder === "postgres")!;
  expect(built.filter((b) => b.name === "pyo-postgres").length).toBe(postgres.keys.length);
  // `key` is the image's key in release.json: the scans name it pyo/<key>
  // (its file in .trivyignore.d). One image, one key.
  const keys = (built as { name: string; key?: string }[]).map((b) => b.key);
  expect(new Set(keys).size).toBe(built.length);
  for (const b of built as { name: string; key: string }[]) {
    expect(own.find((i) => i.name === b.name)!.keys).toContain(b.key);
  }
});

// CI's development images (dev-images.yml) are release.yml's images, by
// their old nested names under ghcr.io/upsetdev/pyo-dev/: the Rust ones in
// one job of dev-build.yml, the others with release.yml's matrix entries as
// they are.
test("dev-images.yml builds every image release.yml builds", () => {
  type Entry = { image: string; rust?: boolean };
  const yaml = (f: string) => Bun.YAML.parse(readFileSync(join(root, ".github/workflows", f), "utf8")) as any;
  const release: Entry[] = yaml("release.yml").jobs.images.strategy.matrix.include;
  const dev = yaml("dev-images.yml");
  expect(dev.env.DEV_IMAGES).toBe("ghcr.io/upsetdev/pyo-dev");
  const rust = String(yaml("dev-build.yml").jobs.rust.env.RUST_IMAGES).split(" ");
  expect(rust).toEqual(release.filter((e) => e.rust).map((e) => e.image));
  expect(dev.jobs.images.strategy.matrix.include).toEqual(release.filter((e) => !e.rust));
  // On a push to dev, once every other CI job passed.
  const ci = yaml("ci.yml");
  const call = ci.jobs["dev-images"];
  expect(call.uses).toBe("./.github/workflows/dev-images.yml");
  expect(call.if).toBe("github.event_name == 'push' && github.ref == 'refs/heads/dev'");
  expect([...call.needs].sort()).toEqual(Object.keys(ci.jobs).filter((j) => j !== "dev-images").sort());
  // The slow builds run beside the tests, on dev only.
  const build = ci.jobs["dev-build"];
  expect(build.uses).toBe("./.github/workflows/dev-build.yml");
  expect(build.if).toBe(call.if);
  expect(build.needs).toBeUndefined();
});

// Nothing that runs before the tests passed can push an image or sign.
test("only dev-images.yml's own jobs may publish on dev", () => {
  const yaml = (f: string) => Bun.YAML.parse(readFileSync(join(root, ".github/workflows", f), "utf8")) as any;
  const read = { contents: "read" };
  const ci = yaml("ci.yml");
  const build = yaml("dev-build.yml");
  expect(ci.permissions).toEqual(read);
  expect(ci.jobs["dev-build"].permissions).toEqual(read);
  expect(build.permissions).toEqual(read);
  expect(yaml("dev-images.yml").jobs.build.permissions).toEqual(read);
  const { "dev-images": _, ...before } = ci.jobs;
  for (const job of [...Object.values<any>(before), ...Object.values<any>(build.jobs)]) {
    expect(job.permissions?.packages).toBeUndefined();
    expect(job.permissions?.["id-token"]).toBeUndefined();
  }
});

test("the sandbox templates' images are built elsewhere", () => {
  for (const i of own.filter((i) => i.builtBy)) {
    expect(i.builtBy).toBe("upsetdev/pyo-sandbox-images");
    expect(i.placeholder).toBeUndefined();
  }
});
