import { CaretDownIcon, CheckIcon, type Icon } from "@phosphor-icons/react";
import { Menu } from "~/components/ui/Menu";

/** A filter as a small pill that opens its choices; blue while it filters. */
export function FilterChip({
  icon: IconCmp,
  label,
  active,
  menuLabel,
  items,
  value,
  onChange,
  size = "sm",
}: {
  /** "toolbar": 32px, beside small buttons in a page header. */
  size?: "sm" | "toolbar";
  icon: Icon;
  label: string;
  active: boolean;
  menuLabel: string;
  items: { value: string; label: string }[];
  value: string;
  onChange: (v: string) => void;
}) {
  return (
    <Menu
      label={menuLabel}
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
          className={`inline-flex ${size === "toolbar" ? "h-8 px-3" : "h-7 px-2.5"} max-w-[220px] items-center gap-1.5 rounded-full text-[12px] font-medium transition-colors ${
            active ? "bg-primary/15 text-primary hover:bg-primary/20" : "bg-muted text-muted-foreground hover:bg-accent hover:text-foreground"
          }`}
        >
          <IconCmp size={13} className="shrink-0" />
          <span className="truncate">{label}</span>
          <CaretDownIcon size={10} weight="bold" className="shrink-0 opacity-70" />
        </button>
      )}
    />
  );
}
