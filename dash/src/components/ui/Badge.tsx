import type { ReactNode } from "react";
import { STAGE_LABEL, isActive } from "~/lib/pyo/simulation";
import type {
  ServiceStatus,
  ClusterStatus,
  DeploymentStatus,
  ServerStatus,
  WorkloadStatus,
} from "~/lib/pyo/types";

export type Tone =
  "neutral" | "success" | "warning" | "danger" | "info" | "progress";

const toneClass: Record<Tone, string> = {
  neutral: "bg-secondary text-muted-foreground",
  success: "bg-success/12 text-success",
  warning: "bg-warning/12 text-warning",
  danger: "bg-destructive/12 text-destructive",
  info: "bg-primary/12 text-primary dark:text-info",
  progress: "bg-primary/12 text-primary dark:text-info",
};

const dotClass: Record<Tone, string> = {
  neutral: "bg-muted-foreground/60",
  success: "bg-success",
  warning: "bg-warning",
  danger: "bg-destructive",
  // The brighter blue in dark (5:1 on a card); a halo pulses, the dot stays solid.
  info: "bg-primary dark:bg-info",
  progress: "bg-primary text-primary dark:bg-info dark:text-info animate-pulse-dot",
};

/**
 * Main text followed by its facts as small labels, instead of "a · b · c":
 * put the text first, then a <Badge> per fact. Wraps onto a second line
 * when narrow.
 */
export function LabelRow({
  children,
  className = "",
}: {
  children: ReactNode;
  className?: string;
}) {
  return (
    <span className={`inline-flex min-w-0 max-w-full flex-wrap items-center gap-x-1.5 gap-y-1 ${className}`}>
      {children}
    </span>
  );
}

/** Facts in a row: the first as text, each other one as a label. */
export function Facts({ parts, mono }: { parts: ReactNode[]; mono?: boolean }) {
  const [first, ...rest] = parts.filter((p) => p !== null && p !== undefined && p !== "");
  return (
    <LabelRow>
      {first}
      {rest.map((p, i) => (
        <Badge key={i} mono={mono}>
          {p}
        </Badge>
      ))}
    </LabelRow>
  );
}

/** A title with its count as a label beside it: "MySQL" then a "1" badge. */
export function TitleCount({
  children,
  n,
  tone = "neutral",
}: {
  children: ReactNode;
  n: number;
  tone?: Tone;
}) {
  return (
    <span className="inline-flex min-w-0 items-center gap-2">
      <span className="truncate">{children}</span>
      <Badge tone={tone} className="shrink-0 tabular-nums">
        {n}
      </Badge>
    </span>
  );
}

export function Badge({
  tone = "neutral",
  children,
  className = "",
  mono,
}: {
  tone?: Tone;
  children: ReactNode;
  className?: string;
  mono?: boolean;
}) {
  // Never wider than its row: long text ends in "…" and shows whole on hover.
  const text = typeof children === "string" || typeof children === "number";
  return (
    <span
      title={text ? String(children) : undefined}
      className={`inline-flex h-5 max-w-full shrink-0 items-center gap-1.5 overflow-hidden whitespace-nowrap rounded-md px-2 text-[11px] font-medium ${mono ? "font-mono" : ""} ${toneClass[tone]} ${className}`}
    >
      {text ? <span className="min-w-0 truncate">{children}</span> : children}
    </span>
  );
}

export function Dot({
  tone,
  className = "",
}: {
  tone: Tone;
  className?: string;
}) {
  return (
    <span
      aria-hidden
      className={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${dotClass[tone]} ${className}`}
    />
  );
}

/** Status with a dot and a label, so meaning never rests on color alone. */
export function Status({
  tone,
  label,
  className = "",
}: {
  tone: Tone;
  label: ReactNode;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex items-center gap-2 whitespace-nowrap text-[13px] ${className}`}
    >
      <Dot tone={tone} className="h-2 w-2" />
      <span
        className={
          tone === "neutral" ? "text-muted-foreground" : "text-foreground"
        }
      >
        {label}
      </span>
    </span>
  );
}

export const serviceTone: Record<ServiceStatus, Tone> = {
  running: "success",
  deploying: "progress",
  degraded: "warning",
  failed: "danger",
  stopped: "neutral",
  restoring: "progress",
};
export const serviceLabel: Record<ServiceStatus, string> = {
  running: "Running",
  deploying: "Deploying",
  degraded: "Degraded",
  failed: "Failed",
  stopped: "Stopped",
  restoring: "Restoring",
};

/** Degraded only because some replicas have no room on the servers yet. */
export const waitingForRoom = (a: {
  status: ServiceStatus;
  runtime?: { waiting?: number };
}) => a.status === "degraded" && (a.runtime?.waiting ?? 0) > 0;

export function ServiceStatusBadge({
  status,
  waiting,
}: {
  status: ServiceStatus;
  /** Replicas waiting for room on the servers. */
  waiting?: number;
}) {
  if (status === "degraded" && (waiting ?? 0) > 0)
    return <Status tone="warning" label="Waiting for room" />;
  return <Status tone={serviceTone[status]} label={serviceLabel[status]} />;
}

/** A service being deleted, until it's gone. */
export function DeletingStatus() {
  return <Status tone="progress" label="Deleting…" />;
}

export const deploymentTone = (s: DeploymentStatus): Tone =>
  s === "succeeded"
    ? "success"
    : s === "failed"
      ? "danger"
      : s === "cancelled"
        ? "neutral"
        : s === "rolling_back"
          ? "warning"
          : "progress";

export function DeploymentStatusBadge({
  status,
}: {
  status: DeploymentStatus;
}) {
  const tone = deploymentTone(status);
  return (
    <Status
      tone={isActive(status) ? "progress" : tone}
      label={STAGE_LABEL[status]}
    />
  );
}

export const clusterTone: Record<ClusterStatus, Tone> = {
  connected: "success",
  degraded: "warning",
  unreachable: "danger",
  pending: "progress",
};
export const clusterLabel: Record<ClusterStatus, string> = {
  connected: "Connected",
  degraded: "Degraded",
  unreachable: "Unreachable",
  pending: "Connecting",
};

export function ClusterStatusBadge({ status }: { status: ClusterStatus }) {
  return <Status tone={clusterTone[status]} label={clusterLabel[status]} />;
}

/** What a server that isn't ready shows. */
export function downLabel(status: ServerStatus) {
  if (status === "not_ready") return "Offline";
  if (status === "unreachable") return "Unreachable";
  return "Unknown";
}

export function NodeStatusBadge({
  status,
  schedulable,
  maintenance,
}: {
  status: ServerStatus;
  schedulable: boolean;
  maintenance: boolean;
}) {
  if (status !== "ready") return <Status tone="danger" label={downLabel(status)} />;
  if (maintenance) return <Status tone="warning" label="Maintenance" />;
  return (
    <Status
      tone={schedulable ? "success" : "warning"}
      label={schedulable ? "Online" : "Scheduling paused"}
    />
  );
}

export const workloadTone: Record<WorkloadStatus, Tone> = {
  healthy: "success",
  progressing: "progress",
  degraded: "warning",
  failed: "danger",
  stopped: "neutral",
  completed: "neutral",
};

export function WorkloadStatusBadge({ status }: { status: WorkloadStatus }) {
  return (
    <Status
      tone={workloadTone[status]}
      label={status[0].toUpperCase() + status.slice(1)}
    />
  );
}

/** Marks UI that shows simulated, not real, operations. */
export function SimulatedBadge({ className = "" }: { className?: string }) {
  return (
    <Badge tone="neutral" className={className}>
      Simulated
    </Badge>
  );
}
