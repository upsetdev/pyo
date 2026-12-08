import { CaretDownIcon, CheckIcon, ClockIcon, SortAscendingIcon, type Icon } from "@phosphor-icons/react";
import { createContext, useContext } from "react";
import { Menu } from "~/components/ui/Menu";

/** True on a FilterBar's strip, whose surface is the chip's own fill: chips there take a hairline instead. */
export const OnStrip = createContext(false);

/**
 * A filter as a small pill that opens its choices. With `name` it says
 * what it filters: the name alone while it shows everything, and the name
 * with the chosen value, in blue, while it filters. Without `name` it
 * shows the chosen value only (a sort, a time range).
 */
export function FilterChip({
  icon: IconCmp,
  name,
  label,
  active,
  menuLabel,
  items,
  value,
  onChange,
}: {
  icon: Icon;
  /** What it filters: "Status", "Kind". */
  name?: string;
  /** The chosen value. With `name`, left out to use the chosen item's label. */
  label?: string;
  /** It narrows the list now. With `name`, left out when the first item is "all". */
  active?: boolean;
  menuLabel?: string;
  items: { value: string; label: string }[];
  value: string;
  onChange: (v: string) => void;
}) {
  const on = active ?? (name ? value !== items[0]?.value : false);
  const strip = useContext(OnStrip);
  const chosen = label ?? items.find((i) => i.value === value)?.label ?? "";
  return (
    <Menu
      label={menuLabel ?? name ?? chosen}
      align="start"
      width="w-60"
      items={items.map((i) => ({
        label: i.label,
        current: i.value === value,
        icon: i.value === value ? <CheckIcon size={13} weight="bold" className="text-primary" /> : <span className="w-[13px]" />,
        onSelect: () => onChange(i.value),
      }))}
      trigger={(t) => (
        <button
          {...t}
          type="button"
          className={`inline-flex h-8 max-w-[260px] shrink-0 items-center gap-1.5 rounded-full border px-3 text-[12px] font-medium transition-colors ${
            on
              ? "border-transparent bg-primary/15 text-primary hover:bg-primary/20"
              : strip
                ? "border-input text-muted-foreground hover:bg-accent hover:text-foreground"
                : "border-transparent bg-muted text-muted-foreground hover:bg-accent hover:text-foreground"
          }`}
        >
          <IconCmp size={13} className="shrink-0" />
          {name ? (
            <>
              <span className={on ? "shrink-0 opacity-75" : "truncate"}>{name}</span>
              {on ? <span className="truncate">{chosen}</span> : null}
            </>
          ) : (
            <span className="truncate">{chosen}</span>
          )}
          <CaretDownIcon size={10} weight="bold" className="shrink-0 opacity-70" />
        </button>
      )}
    />
  );
}

/** The list's order, as a chip that shows the chosen one. */
export function SortChip<K extends string>({
  value,
  onChange,
  options,
}: {
  value: K;
  onChange: (v: K) => void;
  /** Each order and its label: `{ name: "Name", newest: "Newest" }`. */
  options: Record<K, string>;
}) {
  return (
    <FilterChip
      icon={SortAscendingIcon}
      menuLabel="Sort by"
      items={(Object.entries(options) as [K, string][]).map(([v, label]) => ({ value: v, label }))}
      value={value}
      onChange={(v) => onChange(v as K)}
    />
  );
}

const RANGE_LABEL: Record<string, string> = {
  "1h": "Last hour",
  "24h": "Last 24 hours",
  "7d": "Last 7 days",
  "30d": "Last 30 days",
};

/**
 * How far back a chart looks, as a chip that shows the chosen range. It
 * sits at the top right of the section it changes.
 */
export function RangeChip<R extends string>({
  value,
  onChange,
  ranges,
}: {
  value: R;
  onChange: (r: R) => void;
  /** "1h", "24h", "7d", "30d": the ones this chart has. */
  ranges: readonly R[];
}) {
  return (
    <FilterChip
      icon={ClockIcon}
      menuLabel="Time range"
      items={ranges.map((r) => ({ value: r, label: RANGE_LABEL[r] ?? r }))}
      value={value}
      onChange={(r) => onChange(r as R)}
    />
  );
}
