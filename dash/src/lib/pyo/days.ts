// Lists by day: "Today", "Yesterday", then dates, newest first, as the
// activity and audit logs show them.

/** Items by the day they happened (`at`, ms), each day with its label, in the order given. */
export function byDay<T extends { at: number }>(items: T[]): [string, T[]][] {
  const out = new Map<string, T[]>();
  const today = new Date();
  const yesterday = new Date(Date.now() - 86_400_000);
  const same = (a: Date, b: Date) => a.toDateString() === b.toDateString();
  for (const e of items) {
    const d = new Date(e.at);
    const label = same(d, today)
      ? "Today"
      : same(d, yesterday)
        ? "Yesterday"
        : d.toLocaleDateString(undefined, {
            weekday: "short",
            day: "numeric",
            month: "short",
            ...(d.getFullYear() === today.getFullYear() ? {} : { year: "numeric" }),
          });
    out.set(label, [...(out.get(label) ?? []), e]);
  }
  return [...out];
}

/** "14:05", in the visitor's own clock. */
export const clockTime = (at: number) => new Date(at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
