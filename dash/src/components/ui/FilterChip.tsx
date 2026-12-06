import { CaretDownIcon, CheckIcon, SortAscendingIcon, type Icon } from "@phosphor-icons/react";
import { Menu } from "~/components/ui/Menu";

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
          // No fill at rest, so it reads the same on a page and on a list's strip.
          className={`inline-flex h-8 max-w-[260px] shrink-0 items-center gap-1.5 rounded-full border px-3 text-[12px] font-medium transition-colors ${
            on
              ? "border-primary/25 bg-primary/15 text-primary hover:bg-primary/20"
              : "border-input text-muted-foreground hover:bg-accent hover:text-foreground"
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
