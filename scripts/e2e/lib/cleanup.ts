// Undo steps of a test or a fixture: last registered runs first, every
// one runs even when an earlier one fails, and the failures come back.

export class Cleanup {
  private items: { label: string; fn: () => unknown }[] = [];

  add(label: string, fn: () => unknown): void {
    this.items.push({ label, fn });
  }

  get size(): number {
    return this.items.length;
  }

  /** Runs them, last first. Returns "label: error" for each that failed. */
  async run(log: (line: string) => void = () => {}): Promise<string[]> {
    const failed: string[] = [];
    while (this.items.length > 0) {
      const { label, fn } = this.items.pop()!;
      try {
        log(`Cleanup: ${label}`);
        await fn();
      } catch (e) {
        failed.push(`${label}: ${firstLine(e)}`);
      }
    }
    return failed;
  }
}

export function firstLine(e: unknown): string {
  const text = e instanceof Error ? e.message : String(e);
  return text.split("\n").find((l) => l.trim() !== "")?.trim() ?? "no message";
}
