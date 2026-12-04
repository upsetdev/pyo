// Pyo's API with an API key: /api/v1/state, /api/v1/ops and the rest.

import { addSecret, hide } from "./secrets";

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
    readonly body: any,
  ) {
    super(message);
  }
}

export class Api {
  constructor(
    readonly url: string,
    private readonly key: string,
  ) {
    addSecret(key);
  }

  async call(method: string, path: string, body?: unknown): Promise<any> {
    const res = await fetch(`${this.url}${path}`, {
      method,
      headers: {
        authorization: `Bearer ${this.key}`,
        ...(body === undefined ? {} : { "content-type": "application/json" }),
      },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(120_000),
    });
    const text = await res.text();
    let json: any = text;
    try {
      json = text ? JSON.parse(text) : null;
    } catch {}
    if (!res.ok) {
      const why = typeof json === "object" && json?.error ? json.error : text.slice(0, 300);
      throw new ApiError(hide(`${method} ${path} answered ${res.status}: ${why}`), res.status, json);
    }
    return json;
  }

  state(): Promise<any> {
    return this.call("GET", "/api/v1/state");
  }

  op(body: Record<string, unknown>): Promise<any> {
    return this.call("POST", "/api/v1/ops", body);
  }

  meta(): Promise<{ version: string; publicUrl: string | null }> {
    return this.call("GET", "/api/v1/meta");
  }

  /**
   * Whether this Pyo has an op. Sends it with no fields: Pyo names a field
   * it misses for an op it has, and says it doesn't take the name for one
   * it hasn't. TODO(unverified): the second message's wording, from
   * error.rs json_message ("\"x\" isn't a value it takes.") and ops.rs
   * op_error ("There's no operation named x."), checked only in the code.
   */
  async hasOp(op: string): Promise<boolean> {
    try {
      await this.op({ op });
      return true;
    } catch (e) {
      if (!(e instanceof ApiError) || e.status !== 400) throw e;
      return !isUnknownOp(op, String(e.body?.error ?? ""));
    }
  }
}

export function isUnknownOp(op: string, error: string): boolean {
  return error.includes(`"${op}" isn't a value it takes`) || error.includes(`no operation named ${op}`);
}

/** A new id Pyo takes for a dashboard-made object: `<prefix>_` then 4 to 40 of [a-z0-9_-]. */
export function newId(prefix: string, run: string): string {
  const rand = crypto.getRandomValues(new Uint8Array(4));
  return `${prefix}_e2e${run}${Array.from(rand, (b) => b.toString(16).padStart(2, "0")).join("")}`;
}
