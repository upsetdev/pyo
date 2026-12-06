import { Badge, LabelRow } from "~/components/ui/Badge";
import { plural, portsTakenText } from "~/lib/pyo/format";
import { serversOf, usePyo } from "~/lib/pyo/store";
import { CodeText } from "./common";
import { SetupChecklist, type SetupCheck } from "./SetupChecklist";
import { TailnetLockWait } from "./TailnetLock";

/** What the agent has reported so far, ticked off as it comes in. */
export function ClusterChecklist({ clusterId }: { clusterId: string }) {
  const s = usePyo();
  const c = s.clusters.find((x) => x.id === clusterId);
  const nodes = serversOf(s, clusterId);
  const ready = nodes.filter((n) => n.status === "ready").length;
  const connected = !!c && c.status !== "pending";
  const defaultClass = c?.capabilities.storageClasses.find((x) => x.isDefault);

  const checks: SetupCheck[] = [
    {
      label: "Agent connected",
      done: connected,
      detail: connected ? (
        <LabelRow>
          {c?.distribution} {c?.version}
          <Badge>agent {c?.connection.agentVersion ?? ""}</Badge>
        </LabelRow>
      ) : (
        "Waiting for the command…"
      ),
    },
    {
      label: "Servers",
      done: connected && nodes.length > 0,
      detail: nodes.length
        ? `${plural(nodes.length, "server")}, ${ready} ready`
        : undefined,
    },
    {
      label: "Gateway",
      done:
        connected &&
        c?.capabilities.ingressController !== "none" &&
        !c?.capabilities.gatewayError,
      detail: connected ? (
        c?.capabilities.gatewayPortsTaken?.length ? (
          c.capabilities.gatewayPortsTaken.map(portsTakenText).join(". ")
        ) : c?.capabilities.gatewayError ? (
          <CodeText text={c.capabilities.gatewayError} />
        ) : c?.capabilities.ingressController === "envoy" ? (
          "Running"
        ) : (
          "Not running yet: domains won't answer"
        )
      ) : undefined,
    },
    {
      label: "Storage",
      done: connected && !!defaultClass,
      detail: connected
        ? defaultClass
          ? "Ready"
          : "None: services with volumes can't deploy"
        : undefined,
    },
    {
      label: "Usage metrics",
      done: connected && !!c?.capabilities.metricsServer,
      detail: connected
        ? c?.capabilities.metricsServer
          ? "Ready"
          : "Not installed: CPU and memory show as 0"
        : undefined,
    },
  ];

  return (
    <>
      <SetupChecklist
        title="Waiting for it to connect"
        checks={checks.map((ch, i) =>
          i >= 2 ? { ...ch, missing: connected && !ch.done } : ch,
        )}
      />
      {/* Its hostname isn't known: any of Pyo's machines that waits. */}
      {connected ? null : <TailnetLockWait />}
    </>
  );
}
