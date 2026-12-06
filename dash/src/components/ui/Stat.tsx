import type { ReactNode } from "react";
import { AppLink } from "./AppLink";

// One look for every number at a glance: a small label, the number, and an
// optional line under it. StatTile stands alone in a StatGrid. StatCell is
// the same inside a surface. StatTab is a cell as a tab that picks what a
// chart under it shows.

const LABEL = "truncate text-[12px] text-muted-foreground";
const VALUE = "text-[20px] font-semibold leading-7 tabular-nums tracking-tight";
const SUB = "truncate text-[11.5px] tabular-nums text-muted-foreground";

const TONE = {
  danger: "text-destructive",
  warning: "text-warning",
  success: "text-success",
} as const;

type StatProps = {
  label: ReactNode;
  /** On the label's right, e.g. the period the number covers. */
  hint?: ReactNode;
  value: ReactNode;
  /** Beside the number: a status dot or a change. */
  beside?: ReactNode;
  sub?: ReactNode;
  tone?: keyof typeof TONE;
};

function StatBody({ label, hint, value, beside, sub, tone }: StatProps) {
  return (
    <>
      <span className="flex items-baseline justify-between gap-2">
        <span className={LABEL}>{label}</span>
        {hint ? <span className="shrink-0 text-[11.5px] text-muted-foreground/80">{hint}</span> : null}
      </span>
      <span className="mt-1 flex min-w-0 flex-wrap items-center gap-x-2">
        <span className={`${VALUE} ${tone ? TONE[tone] : "text-foreground"}`}>{value}</span>
        {beside}
      </span>
      {sub ? <span className={`block ${SUB}`}>{sub}</span> : null}
    </>
  );
}

/** A number at a glance. With `href` the whole tile is a link. */
export function StatTile({
  href,
  children,
  ...stat
}: StatProps & {
  /** A team-relative link, like AppLink's. */
  href?: string;
  /** Under the number: a meter or a sparkline. */
  children?: ReactNode;
}) {
  const cls = "flex min-w-0 flex-col rounded-xl border border-frame-border bg-muted px-4 py-3.5";
  const body = (
    <>
      <StatBody {...stat} />
      {children ? <span className="mt-2 block">{children}</span> : null}
    </>
  );
  return href ? (
    <AppLink href={href} className={`${cls} transition-colors hover:bg-accent`}>
      {body}
    </AppLink>
  ) : (
    <div className={cls}>{body}</div>
  );
}

/** The same number as a cell of a strip inside a surface (no edge of its own). */
export function StatCell({ className = "", ...stat }: StatProps & { className?: string }) {
  return (
    <div className={`flex min-w-0 flex-col px-4 py-3.5 ${className}`}>
      <StatBody {...stat} />
    </div>
  );
}

/** StatTiles side by side, with the same gap everywhere. */
export function StatGrid({
  cols = "grid-cols-2 lg:grid-cols-4",
  children,
}: {
  cols?: string;
  children: ReactNode;
}) {
  return <div className={`grid gap-2 ${cols}`}>{children}</div>;
}

/**
 * A StatTile as a tab, in a `role="tablist"` row above the chart it
 * switches: the selected one is tinted, with the blue line under it.
 */
export function StatTab({
  selected,
  onSelect,
  className = "",
  ...stat
}: StatProps & { selected: boolean; onSelect: () => void; className?: string }) {
  return (
    <button
      type="button"
      role="tab"
      aria-selected={selected}
      onClick={onSelect}
      className={`relative flex min-w-0 flex-col px-4 py-3.5 text-left transition-colors ${selected ? "bg-accent/50" : "hover:bg-accent/25"} ${className}`}
    >
      <StatBody {...stat} />
      {selected ? <span className="absolute inset-x-0 bottom-0 h-0.5 bg-primary" /> : null}
    </button>
  );
}
