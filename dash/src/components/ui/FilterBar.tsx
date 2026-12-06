import type { ReactNode } from "react";
import { OnStrip } from "~/components/ui/FilterChip";
import { SearchInput } from "~/components/ui/Table";

/**
 * A list's search and filters, as the top strip of the list's own box,
 * the same on every page. The search is always at the strip's left. On
 * its right, in one order: Clear while anything narrows the list, the
 * filter chips (FilterChip with a `name`), the order (SortChip), and the
 * grid or list switch.
 *
 * `attached` when it's the first thing inside the list's surface (a
 * Panel, a table's box): it draws only the line under it. Without it,
 * for a grid of cards or a list of several boxes, it draws its own box
 * and sits directly above them.
 *
 * With no search there is no strip to fill: the chips are a plain row
 * starting on the left, then Clear, with the view switch on the right.
 */
export function FilterBar({
  search,
  children,
  sort,
  right,
  filtering = false,
  onClear,
  attached = false,
}: {
  search?: {
    value: string;
    onChange: (v: string) => void;
    /** What it searches, for screen readers: "Search servers". */
    label: string;
    placeholder?: string;
    /** A key that focuses it from anywhere on the page: "/". */
    shortcut?: string;
  };
  /** The filter chips, and a switch between kinds of rows. */
  children?: ReactNode;
  /** The order: a SortChip, after the filters. */
  sort?: ReactNode;
  /** The grid or list switch. */
  right?: ReactNode;
  /** The search or a filter narrows the list now. */
  filtering?: boolean;
  /** Back to everything: clears the search and every filter. */
  onClear?: () => void;
  /** Inside the list's own surface, as its top strip. */
  attached?: boolean;
}) {
  const clear =
    filtering && onClear ? (
      <button
        type="button"
        onClick={onClear}
        className="inline-flex h-8 shrink-0 items-center rounded-full px-2.5 text-[12px] font-medium text-muted-foreground hover:bg-accent hover:text-foreground"
      >
        Clear
      </button>
    ) : null;
  if (!search)
    return (
      <div className={`flex flex-wrap items-center gap-1.5 ${attached ? "border-b border-divider px-1.5 py-1.5" : ""}`}>
        <OnStrip.Provider value={attached}>
          {children}
          {sort}
          {clear}
          {right ? <div className="ml-auto flex items-center gap-1.5">{right}</div> : null}
        </OnStrip.Provider>
      </div>
    );
  return (
    <div
      role="search"
      className={`flex min-h-11 flex-wrap items-center gap-x-1.5 gap-y-1 px-1.5 py-1.5 ${
        attached ? "border-b border-divider" : "rounded-xl border border-frame-border bg-muted"
      }`}
    >
      <SearchInput
        bare
        size="toolbar"
        value={search.value}
        onChange={search.onChange}
        placeholder={search.placeholder ?? "Search"}
        label={search.label}
        shortcut={search.shortcut}
        className="min-w-40 flex-1"
      />
      {/* Growing to the left: Clear comes first, so the chips, the order and
          the view stay where they are when it shows. */}
      <OnStrip.Provider value>
        <div className="ml-auto flex flex-wrap items-center justify-end gap-1.5">
          {clear}
          {children}
          {sort}
          {right}
        </div>
      </OnStrip.Provider>
    </div>
  );
}
