// HTTP and TLS checks from this host: one request, a steady stream of
// requests that counts failures, and TLS handshakes with openssl.

import { sh } from "./exec";

export type Answer = { status: number; headers: Headers; body: string };

/** One GET. `insecure`: don't check the certificate (private machines get no real one). */
export async function get(url: string, opts: { insecure?: boolean; timeoutMs?: number; headers?: Record<string, string> } = {}): Promise<Answer> {
  const res = await fetch(url, {
    headers: opts.headers,
    redirect: "manual",
    keepalive: false,
    signal: AbortSignal.timeout(opts.timeoutMs ?? 10_000),
    tls: opts.insecure ? { rejectUnauthorized: false } : undefined,
  } as RequestInit);
  return { status: res.status, headers: res.headers, body: await res.text() };
}

/** Whether `url` answers with `status` (200 by default). */
export async function answers(url: string, opts: { insecure?: boolean; status?: number } = {}): Promise<boolean> {
  try {
    return (await get(url, opts)).status === (opts.status ?? 200);
  } catch {
    return false;
  }
}

export type Sample = { sent: number; failed: number; failures: { atMs: number; why: string }[] };

/**
 * Requests to `url` at `rate` a second, each on a new connection, with no
 * retries, until stop(). A request fails on an error or a status other
 * than 200.
 */
export function sampler(url: string, opts: { rate?: number; insecure?: boolean } = {}) {
  const every = 1000 / (opts.rate ?? 5);
  const out: Sample = { sent: 0, failed: 0, failures: [] };
  const start = Date.now();
  let stopped = false;
  const pending = new Set<Promise<void>>();
  const one = async () => {
    out.sent++;
    try {
      const a = await get(url, { insecure: opts.insecure, timeoutMs: 10_000 });
      if (a.status !== 200) throw new Error(`status ${a.status}`);
    } catch (e) {
      out.failed++;
      if (out.failures.length < 50) out.failures.push({ atMs: Date.now() - start, why: e instanceof Error ? e.message : String(e) });
    }
  };
  const loop = (async () => {
    while (!stopped) {
      const p = one().finally(() => pending.delete(p));
      pending.add(p);
      await Bun.sleep(every);
    }
  })();
  return {
    async stop(): Promise<Sample> {
      stopped = true;
      await loop;
      await Promise.all(pending);
      return out;
    },
  };
}

export type Handshake = { ok: boolean; protocol?: string; group?: string; output: string };

/**
 * A TLS handshake with openssl s_client -brief, to `address` with SNI
 * `host`. `groups` limits the key exchange groups offered, `tls` the
 * version. Needs OpenSSL 3.5 or newer for X25519MLKEM768.
 */
export async function handshake(host: string, address: string, opts: { groups?: string; tls?: "1.2" | "1.3"; port?: number } = {}): Promise<Handshake> {
  const argv = ["openssl", "s_client", "-connect", `${address}:${opts.port ?? 443}`, "-servername", host, "-brief"];
  if (opts.groups) argv.push("-groups", opts.groups);
  if (opts.tls === "1.2") argv.push("-tls1_2");
  if (opts.tls === "1.3") argv.push("-tls1_3");
  const r = await sh(argv, { stdin: "", timeoutMs: 20_000, check: false });
  return parseHandshake(r.code, `${r.stdout}\n${r.stderr}`);
}

/** s_client -brief's lines: "Protocol version: TLSv1.3", "Negotiated TLS1.3 group: X25519MLKEM768" (OpenSSL 3.5). */
export function parseHandshake(code: number, output: string): Handshake {
  const protocol = /^Protocol version: (\S+)/m.exec(output)?.[1];
  const group = /^Negotiated TLS1\.3 group: (\S+)/m.exec(output)?.[1] ?? /^(?:Peer|Server) Temp Key: ([^,\s]+)/m.exec(output)?.[1];
  return { ok: code === 0 && /CONNECTION ESTABLISHED/.test(output), protocol, group, output };
}

/** The HTTP version curl used for one request with --http2: "2" or "1.1". */
export async function httpVersion(url: string, insecure: boolean): Promise<string> {
  const argv = ["curl", "-sS", "--http2", "-o", "/dev/null", "-w", "%{http_version}", "--max-time", "15", url];
  if (insecure) argv.splice(1, 0, "-k");
  return (await sh(argv, { timeoutMs: 20_000 })).stdout.trim();
}

/** The OpenSSL version on this host, like [3, 5]. */
export async function opensslVersion(): Promise<[number, number]> {
  const r = await sh(["openssl", "version"], { check: false });
  const m = /OpenSSL (\d+)\.(\d+)/.exec(r.stdout);
  return m ? [Number(m[1]), Number(m[2])] : [0, 0];
}
