import { useEffect, useRef, useState, type ReactNode } from "react";
import { useHosted } from "~/components/pyo/Managed";
import { ButtonLink } from "~/components/ui/Button";
import { Callout } from "~/components/ui/Panel";
import { addServerGate, type AddServerGate as Gate, type CanAddServer } from "~/lib/pyo/addServerGate";
import { fetchCanAddServer } from "~/lib/pyo/backend";
import { isTeamAdmin, roleIn, usePyo } from "~/lib/pyo/store";

/**
 * Whether the team may add a server, asked as the form mounts (hosted Pyo
 * only). Once open it stays open: the API's 402 covers a plan that changes.
 */
export function useAddServerGate(): Gate {
  const hosted = useHosted();
  const team = usePyo().currentTeamId;
  const [answer, setAnswer] = useState<{ team: string; value: CanAddServer | "failed" } | null>(null);
  useEffect(() => {
    if (!hosted || !team) return;
    let off = false;
    fetchCanAddServer(team).then(
      (value) => !off && setAnswer({ team, value }),
      () => !off && setAnswer({ team, value: "failed" }),
    );
    return () => {
      off = true;
    };
  }, [hosted, team]);
  const open = useRef(false);
  const gate = addServerGate(hosted, answer?.team === team ? answer.value : undefined, open.current);
  if (gate.kind === "open") open.current = true;
  return gate;
}

/** Why the team can't add a server, and where to fix it. */
export function AddServerRefused({ message }: { message: string }) {
  const admin = isTeamAdmin(roleIn(usePyo()));
  return (
    <Callout tone="warning">
      {message}{" "}
      {admin ? (
        <ButtonLink href="/settings/billing" size="xs" variant="secondary">
          Billing
        </ButtonLink>
      ) : (
        "Ask a team owner or admin."
      )}
    </Callout>
  );
}

/** The form once the team may add a server. Nothing until that's known. */
export function AddServerGate({ children }: { children: ReactNode }) {
  const gate = useAddServerGate();
  if (gate.kind === "wait") return null;
  if (gate.kind === "refused") return <AddServerRefused message={gate.message} />;
  return <>{children}</>;
}
