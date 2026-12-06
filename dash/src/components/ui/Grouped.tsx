import { CheckCircleIcon, type Icon } from "@phosphor-icons/react";
import type { ReactNode } from "react";
import { Button } from "./Button";

// Grouped lists, as in a settings app: a page is a narrow column of
// sections, each a small label over one rounded group of rows. A row is an
// icon, a title and a muted line, with its controls on the right. Notes go
// under a group in muted text.

/**
 * The page's column and its title row: a small title, actions on the
 * right. Settings and lists are one narrow column. `wide` is for pages
 * that lay their sections side by side (the overview, dashboards).
 */
export function GroupedPage({
  title,
  subtitle,
  actions,
  wide,
  children,
}: {
  title: ReactNode;
  /** A muted line under the title (where a thing lives). */
  subtitle?: ReactNode;
  actions?: ReactNode;
  wide?: boolean;
  children: ReactNode;
}) {
  return (
    <div className={`mx-auto w-full ${wide ? "max-w-[1120px]" : "max-w-[680px]"} px-4 pb-16 pt-8 md:px-6 md:pt-12`}>
      <div className="mb-6 flex min-h-8 flex-wrap items-center justify-between gap-3">
        <div className="min-w-0">
          <h1 className="truncate text-[17px] font-semibold tracking-tight text-foreground">{title}</h1>
          {subtitle ? <p className="mt-0.5 text-[12.5px] text-muted-foreground">{subtitle}</p> : null}
        </div>
        {actions ? <div className="flex flex-wrap items-center gap-2">{actions}</div> : null}
      </div>
      <div className="space-y-7">{children}</div>
    </div>
  );
}

/** A number at a glance: an icon, the value with an optional dot, and what it counts. */
export function Stat({
  icon: IconCmp,
  value,
  label,
  tone,
}: {
  icon: Icon;
  value: ReactNode;
  label: ReactNode;
  /** Beside the value, e.g. a status dot. */
  tone?: ReactNode;
}) {
  return (
    <div className="flex min-w-0 items-center gap-3 rounded-xl border border-frame-border bg-muted p-3.5">
      <span className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-accent text-muted-foreground">
        <IconCmp size={16} />
      </span>
      <span className="min-w-0">
        <span className="flex items-center gap-2 text-[17px] font-semibold tabular-nums tracking-tight text-foreground">
          <span className="truncate">{value}</span>
          {tone}
        </span>
        <span className="block truncate text-[12px] text-muted-foreground">{label}</span>
      </span>
    </div>
  );
}

/** A label over a group, with an optional icon and controls on its right. */
export function Section({
  label,
  icon: IconCmp,
  actions,
  tone,
  children,
}: {
  label?: ReactNode;
  icon?: Icon;
  actions?: ReactNode;
  tone?: "danger";
  children: ReactNode;
}) {
  return (
    <section className="space-y-2">
      {label || actions ? (
        <div className="flex min-h-6 items-center justify-between gap-3 px-1">
          <h2
            className={`flex items-center gap-2 text-[12.5px] font-medium ${tone === "danger" ? "text-destructive" : "text-muted-foreground"}`}
          >
            {IconCmp ? <IconCmp size={14} weight="fill" className="shrink-0" /> : null}
            {label}
          </h2>
          {actions ? <div className="flex items-center gap-2">{actions}</div> : null}
        </div>
      ) : null}
      {children}
    </section>
  );
}

/** One rounded group of rows, divided by hairlines. */
export function Group({ children, tone }: { children: ReactNode; tone?: "danger" }) {
  return (
    <div
      className={`overflow-hidden rounded-xl border ${tone === "danger" ? "border-destructive/15 bg-destructive/[0.07]" : "border-frame-border bg-muted"} [&>*+*]:border-t [&>*+*]:border-divider`}
    >
      {children}
    </div>
  );
}

/**
 * A row: an icon tile, a title and a muted line, and what goes on the
 * right. With `onClick` the whole row is a button (then `right` holds no
 * controls of its own).
 */
export function Row({
  icon: IconCmp,
  iconNode,
  bareIcon,
  title,
  subtitle,
  right,
  onClick,
  children,
}: {
  icon?: Icon;
  /** Any icon content instead of `icon` (a logo, an avatar). */
  iconNode?: ReactNode;
  /** `iconNode` as it is, without the tile behind it (an avatar). */
  bareIcon?: boolean;
  title: ReactNode;
  subtitle?: ReactNode;
  right?: ReactNode;
  onClick?: () => void;
  /** Shown under the row's line, full width (a field, a note). */
  children?: ReactNode;
}) {
  const icon =
    iconNode && bareIcon ? (
      <span className="flex size-8 shrink-0 items-center justify-center">{iconNode}</span>
    ) : IconCmp || iconNode ? (
      <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-accent text-muted-foreground">
        {iconNode ?? (IconCmp ? <IconCmp size={15} /> : null)}
      </span>
    ) : null;
  const line = (
    <div className="flex min-h-9 items-center gap-3">
      {icon}
      <div className="min-w-0 flex-1">
        <div className="truncate text-[13px] font-medium text-foreground">{title}</div>
        {subtitle ? <div className="truncate text-[12px] text-muted-foreground">{subtitle}</div> : null}
      </div>
      {right ? <div className="flex shrink-0 items-center gap-2">{right}</div> : null}
    </div>
  );
  if (onClick)
    return (
      <button
        type="button"
        onClick={onClick}
        className="block w-full px-3 py-2.5 text-left transition-colors hover:bg-accent/60 focus-visible:bg-accent/60 focus-visible:outline-none"
      >
        {line}
      </button>
    );
  return (
    <div className="px-3 py-2.5">
      {line}
      {children ? <div className="mt-2.5">{children}</div> : null}
    </div>
  );
}

/** A fact as a compact row of a group: its label on the left, the value on the right. */
export function DetailRow({
  icon: IconCmp,
  label,
  children,
}: {
  icon?: Icon;
  label: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="flex min-h-10 items-center gap-2.5 px-3.5 py-2 text-[13px]">
      {IconCmp ? <IconCmp size={14} className="shrink-0 text-muted-foreground" /> : null}
      <span className="shrink-0 text-[12.5px] text-muted-foreground">{label}</span>
      <div className="ml-auto flex min-w-0 items-center justify-end gap-2 text-right">{children}</div>
    </div>
  );
}

/** A row to pick, one of a group's (a radio): a check marks the chosen one. */
export function ChoiceRow({
  name,
  value,
  checked,
  onSelect,
  icon: IconCmp,
  title,
  subtitle,
  disabled,
}: {
  name: string;
  value: string;
  checked: boolean;
  onSelect: (value: string) => void;
  icon?: Icon;
  title: ReactNode;
  subtitle?: ReactNode;
  disabled?: boolean;
}) {
  return (
    <label
      className={`flex min-h-9 items-center gap-3 px-3 py-2.5 transition-colors ${checked ? "bg-accent/70" : "hover:bg-accent/40"} ${disabled ? "cursor-not-allowed opacity-60" : "cursor-pointer"} has-[:focus-visible]:bg-accent/70`}
    >
      <input
        type="radio"
        name={name}
        value={value}
        checked={checked}
        disabled={disabled}
        onChange={() => onSelect(value)}
        className="sr-only"
      />
      {IconCmp ? (
        <span
          className={`flex size-8 shrink-0 items-center justify-center rounded-lg ${checked ? "bg-primary/15 text-primary" : "bg-accent text-muted-foreground"}`}
        >
          <IconCmp size={15} />
        </span>
      ) : null}
      <span className="min-w-0 flex-1">
        <span className="block truncate text-[13px] font-medium text-foreground">{title}</span>
        {subtitle ? <span className="block truncate text-[12px] text-muted-foreground">{subtitle}</span> : null}
      </span>
      <CheckCircleIcon
        size={17}
        weight="fill"
        aria-hidden
        className={`shrink-0 text-primary transition-opacity ${checked ? "opacity-100" : "opacity-0"}`}
      />
    </label>
  );
}

/** Under a group of fields while it has unsaved changes: Discard and Save. */
export function SaveBar({
  onDiscard,
  onSave,
  disabled,
  label = "Save",
}: {
  onDiscard: () => void;
  onSave: () => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <div className="flex items-center justify-end gap-2 px-1 pt-1">
      <span className="mr-auto text-[12px] text-muted-foreground">Unsaved changes</span>
      <Button size="sm" variant="ghost" onClick={onDiscard}>
        Discard
      </Button>
      <Button size="sm" disabled={disabled} onClick={onSave}>
        {label}
      </Button>
    </div>
  );
}

/** Muted notes under a group, each with a small icon. */
export function Footnotes({ items }: { items: { icon: Icon; text: ReactNode }[] }) {
  if (!items.length) return null;
  return (
    <ul className="space-y-1.5 px-1 pt-1">
      {items.map((n, i) => (
        <li key={i} className="flex items-start gap-2 text-[12px] text-muted-foreground">
          <n.icon size={13} className="mt-[2px] shrink-0" />
          <span>{n.text}</span>
        </li>
      ))}
    </ul>
  );
}
