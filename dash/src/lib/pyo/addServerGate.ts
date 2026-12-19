// Whether an add-server form shows. On a hosted Pyo a team needs a plan that
// covers one more server: the API answers (GET /can-add-server, the same
// check that refuses a new server with 402). Self-hosted Pyo always shows it.

/** The API's answer. */
export type CanAddServer = { allowed: boolean; message: string | null };

export type AddServerGate =
  /** Not known yet: show nothing, make nothing. */
  | { kind: "wait" }
  | { kind: "open" }
  | { kind: "refused"; message: string };

const REFUSED = "This team can't add a server now. See Settings › Billing.";

/**
 * `hosted`: undefined until the API said. `answer`: undefined while asked,
 * "failed" when asking failed (the form shows: the API still refuses with
 * its 402). `wasOpen`: the form showed already, so it stays.
 */
export function addServerGate(
  hosted: boolean | undefined,
  answer: CanAddServer | "failed" | undefined,
  wasOpen: boolean,
): AddServerGate {
  if (wasOpen || hosted === false) return { kind: "open" };
  if (hosted === undefined || answer === undefined) return { kind: "wait" };
  if (answer === "failed" || answer.allowed) return { kind: "open" };
  return { kind: "refused", message: answer.message || REFUSED };
}
