import { CaretRightIcon, CheckIcon, CopyIcon, CornersOutIcon } from "@phosphor-icons/react";
import { useState, type ReactNode } from "react";
import { AppLink } from "~/components/ui/AppLink";
import { Dialog } from "~/components/ui/Dialog";
import { SearchInput } from "~/components/ui/Table";
import { Tooltip } from "~/components/ui/Tooltip";
import { copyText } from "~/lib/pyo/clipboard";
import { compact } from "~/lib/pyo/format";

// The Analytics page's breakdowns: a card with its top rows as bars.

export type Row = {
  key: string;
  label: ReactNode;
  /** The label as text: for the filter, and shown on hover. */
  text?: string;
  value: number;
  /** Shown under the row when it's opened (a path's full URLs). */
  children?: Row[];
  /** Where the row leads (its requests in Logs). */
  href?: string;
  /** Its full address, shown on hover with a copy button. */
  tip?: string;
};
/** Rows a card shows; the expand button shows them all. */
const SHOWN = 8;

/**
 * One breakdown as its own card: a title and a summary line, the column's
 * name, the top rows over bars as long as their share, and an expand
 * button that opens every row with a filter.
 */
export function Card({
  title,
  summary,
  column,
  rows,
  mono,
  note,
  empty = "No data for this range",
}: {
  title: string;
  summary: ReactNode;
  column: string;
  rows: Row[];
  mono?: boolean;
  note?: string;
  empty?: ReactNode;
}) {
  const [all, setAll] = useState(false);
  const sorted = [...rows].sort((x, y) => y.value - x.value);
  return (
    <section aria-label={title} className="flex h-full min-w-0 flex-col rounded-xl border border-frame-border bg-muted">
      <div className="flex items-start justify-between gap-3 px-4 pb-2 pt-3.5">
        <div className="min-w-0">
          <h2 className="text-[13px] font-semibold text-foreground">{title}</h2>
          <p className="mt-0.5 truncate text-[12px] text-muted-foreground">{summary}</p>
        </div>
        {rows.length > SHOWN ? (
          <button
            type="button"
            onClick={() => setAll(true)}
            aria-label={`Show all: ${title}`}
            title="Show all"
            className="-mr-1.5 inline-flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
          >
            <CornersOutIcon size={14} />
          </button>
        ) : null}
      </div>
      {rows.length ? (
        <>
          <div className="flex justify-end px-4 pb-1 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">
            {column}
          </div>
          <Rows rows={sorted.slice(0, SHOWN)} mono={mono} />
        </>
      ) : (
        <p className="flex min-h-40 flex-1 items-center justify-center px-4 pb-6 text-center text-[12.5px] text-muted-foreground">
          {empty}
        </p>
      )}
      <Dialog open={all} onClose={() => setAll(false)} title={title} description={summary} width="max-w-2xl">
        {all ? <AllRows rows={sorted} mono={mono} column={column} note={note} /> : null}
      </Dialog>
    </section>
  );
}

/** Rows over bars, each opening to its children (a path's URLs). */
function Rows({ rows, mono }: { rows: Row[]; mono?: boolean }) {
  const [open, setOpen] = useState<string | null>(null);
  const top = Math.max(1, ...rows.map((r) => r.value));
  return (
    <ul className="flex-1 space-y-0.5 px-2 pb-2">
      {rows.map((r) => {
        const opened = open === r.key && !!r.children?.length;
        return (
          <li key={r.key}>
            <BarRow
              r={r}
              top={top}
              mono={mono}
              open={r.children?.length ? opened : undefined}
              onToggle={() => setOpen(opened ? null : r.key)}
            />
            {opened ? (
              <ul className="mb-1 ml-4 space-y-0.5 border-l border-divider pl-2">
                {r.children!.map((c) => (
                  <li key={c.key}>
                    <BarRow r={c} top={top} mono small />
                  </li>
                ))}
              </ul>
            ) : null}
          </li>
        );
      })}
    </ul>
  );
}

/** Every row of a card, with a filter. */
function AllRows({ rows, mono, column, note }: { rows: Row[]; mono?: boolean; column: string; note?: string }) {
  const [query, setQuery] = useState("");
  const shown = rows.filter(
    (r) => !query || (r.text ?? String(r.label)).toLowerCase().includes(query.toLowerCase()),
  );
  return (
    <div className="space-y-2">
      <SearchInput value={query} onChange={setQuery} placeholder="Filter…" label="Filter" className="w-full" />
      <div className="max-h-[60vh] overflow-y-auto rounded-xl bg-background/40">
        <div className="flex justify-end px-4 pb-1 pt-2 text-[11px] font-medium uppercase tracking-wider text-muted-foreground">
          {column}
        </div>
        {shown.length ? (
          <Rows rows={shown} mono={mono} />
        ) : (
          <p className="px-4 py-8 text-center text-[12.5px] text-muted-foreground">Nothing matches</p>
        )}
      </div>
      {note ? <p className="px-1 text-[12px] text-muted-foreground">{note}</p> : null}
    </div>
  );
}

/** A row of a top list: its label over a bar as long as its share, the
 * number on the right. A row with an address shows it on hover, with a
 * copy button at the end. */
function BarRow({
  r,
  top,
  mono,
  small,
  open,
  onToggle,
}: {
  r: Row;
  top: number;
  mono?: boolean;
  small?: boolean;
  /** Whether its children show; undefined when it has none. */
  open?: boolean;
  onToggle?: () => void;
}) {
  const text = (
    <span
      className={`block min-w-0 truncate ${mono ? (small ? "font-mono text-[11.5px]" : "font-mono text-[12px]") : ""}`}
      title={r.tip ? undefined : (r.text ?? (typeof r.label === "string" ? r.label : undefined))}
    >
      {r.label}
    </span>
  );
  const body = (
    <>
      <span
        aria-hidden
        className="absolute inset-y-0 left-0 rounded-md bg-primary/10 transition-colors group-hover:bg-primary/18"
        style={{ width: `${(r.value / top) * 100}%` }}
      />
      <span className="relative flex min-w-0 items-center gap-1.5">
        {open !== undefined ? (
          <CaretRightIcon
            size={11}
            className={`shrink-0 text-muted-foreground transition-transform ${open ? "rotate-90" : ""}`}
          />
        ) : null}
        {r.tip ? (
          <>
            <Tooltip
              focusable={false}
              className="min-w-0"
              content={<span className="block max-w-[28rem] break-all font-mono text-[10.5px] leading-snug">{r.tip}</span>}
            >
              {text}
            </Tooltip>
            <CopyInline value={r.tip} />
          </>
        ) : (
          text
        )}
      </span>
      <span className={`relative shrink-0 tabular-nums ${small ? "text-[12px] text-muted-foreground" : ""}`}>
        {compact(r.value)}
      </span>
    </>
  );
  // w-full: a button is only as wide as its content otherwise, so the
  // number would sit beside the label and a long label couldn't truncate.
  const cls = `group relative flex w-full min-w-0 flex-1 items-center justify-between gap-3 rounded-md px-2.5 text-left ${small ? "h-7 text-[12px]" : "h-8 text-[13px]"}`;
  const row =
    open !== undefined ? (
      <button type="button" aria-expanded={open} onClick={onToggle} className={cls}>
        {body}
      </button>
    ) : r.href ? (
      <AppLink href={r.href} className={`${cls} transition-colors hover:bg-accent/40`}>
        {body}
      </AppLink>
    ) : (
      <div className={cls}>{body}</div>
    );
  return row;
}

/** A copy button right after a row's label. The row itself is a link or a
 * button, so this is a span that keeps its click to itself. */
function CopyInline({ value }: { value: string }) {
  const [done, setDone] = useState(false);
  const copy = async (e: React.SyntheticEvent) => {
    e.preventDefault();
    e.stopPropagation();
    try {
      await copyText(value);
      setDone(true);
      setTimeout(() => setDone(false), 1200);
    } catch {
      // Nothing could copy it.
    }
  };
  return (
    <span
      role="button"
      tabIndex={0}
      aria-label="Copy the address"
      title="Copy the address"
      onClick={copy}
      onKeyDown={(e) => (e.key === "Enter" || e.key === " ") && copy(e)}
      className="inline-flex size-5 shrink-0 items-center justify-center rounded text-muted-foreground opacity-0 transition hover:bg-accent hover:text-foreground focus:opacity-100 group-hover:opacity-100"
    >
      {done ? <CheckIcon size={12} className="text-success" /> : <CopyIcon size={12} />}
    </span>
  );
}
