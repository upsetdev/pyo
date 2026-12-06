import type { ReactNode } from "react";
import { SearchInput } from "~/components/ui/Table";

/**
 * A list's search and filters, in one row above it, the same on every
 * page: the search, then the filter chips (FilterChip with a `name`), then
 * Clear while anything narrows the list. On the right: how many show
 * while it's narrowed, the order (SortChip) and the view.
 */
export function FilterBar({
  search,
  children,
  right,
  filtering = false,
  count,
  onClear,
}: {
  search?: {
    value: string;
    onChange: (v: string) => void;
    /** What it searches, for screen readers: "Search servers". */
    label: string;
    placeholder?: string;
    /** A key that focuses it from anywhere on the page: "/". */
    shortcut?: string;
    /** Its width from sm up. */
    width?: string;
  };
  /** The filter chips. */
  children?: ReactNode;
  /** The order and the view. */
  right?: ReactNode;
  /** The search or a filter narrows the list now. */
  filtering?: boolean;
  /** How many show, while narrowed: "3 of 12 servers". */
  count?: string;
  /** Back to everything: clears the search and every filter. */
  onClear?: () => void;
}) {
  const shown = filtering && count;
  return (
    <div className="flex flex-wrap items-center gap-1.5" role={search ? "search" : undefined}>
      {search ? (
        <SearchInput
          size="toolbar"
          value={search.value}
          onChange={search.onChange}
          placeholder={search.placeholder ?? "Search"}
          label={search.label}
          shortcut={search.shortcut}
          className={`w-full ${search.width ?? "sm:w-64"}`}
        />
      ) : null}
      {children}
      {filtering && onClear ? (
        <button
          type="button"
          onClick={onClear}
          className="inline-flex h-8 shrink-0 items-center rounded-full px-2.5 text-[12px] font-medium text-muted-foreground hover:bg-accent hover:text-foreground"
        >
          Clear
        </button>
      ) : null}
      {shown || right ? (
        <div className="ml-auto flex items-center gap-1.5">
          {shown ? (
            <span aria-live="polite" className="px-1.5 text-[12px] tabular-nums text-muted-foreground">
              {count}
            </span>
          ) : null}
          {right}
        </div>
      ) : null}
    </div>
  );
}
