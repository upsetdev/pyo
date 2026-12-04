// The pyo CLI against the test Pyo. The URL and key go in its env
// (PYO_URL, PYO_API_KEY), never in argv.

import { chmodSync, existsSync, mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { sh } from "./exec";
import { RELEASES } from "./release";
import type { ExecResult } from "./types";

export class Cli {
  constructor(
    readonly bin: string,
    private readonly url: string,
    private readonly key: string,
  ) {}

  env(): Record<string, string> {
    return { PYO_URL: this.url, PYO_API_KEY: this.key, PYO_NO_UPDATE_CHECK: "1", NO_COLOR: "1" };
  }

  run(args: string[], opts: { cwd?: string; stdin?: string; timeoutMs?: number; check?: boolean } = {}): Promise<ExecResult> {
    return sh([this.bin, ...args], { ...opts, env: this.env() });
  }

  async json(args: string[]): Promise<any> {
    const r = await this.run([...args, "--json"]);
    return JSON.parse(r.stdout);
  }
}

/**
 * The CLI binary to use: PYO_BIN when set, else the release's own
 * (pyo-linux-<arch>), downloaded into `dir` once and checked against the
 * release's .sha256 asset.
 */
export async function cliBinary(version: string, dir: string): Promise<string> {
  if (process.env.PYO_BIN) return process.env.PYO_BIN;
  const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
  if (process.platform !== "linux") throw new Error("Set PYO_BIN to a pyo CLI: the runner downloads only the Linux one.");
  const asset = `pyo-linux-${arch}`;
  const path = join(dir, `pyo-${version}`);
  if (existsSync(path)) return path;
  mkdirSync(dir, { recursive: true });
  const base = `${RELEASES}/v${version}`;
  const [bin, sum] = await Promise.all([
    fetch(`${base}/${asset}`).then(okBytes),
    fetch(`${base}/${asset}.sha256`).then((r) => okBytes(r).then((b) => new TextDecoder().decode(b))),
  ]);
  const want = sum.trim().split(/\s+/)[0];
  const got = new Bun.CryptoHasher("sha256").update(bin).digest("hex");
  if (got !== want) throw new Error(`The pyo CLI of ${version} doesn't match its .sha256 (${got} vs ${want}).`);
  writeFileSync(path, bin);
  chmodSync(path, 0o755);
  await sh([path, "version"], { timeoutMs: 30_000 });
  return path;
}

async function okBytes(r: Response): Promise<Uint8Array> {
  if (!r.ok) throw new Error(`${r.url} answered ${r.status}.`);
  return new Uint8Array(await r.arrayBuffer());
}
