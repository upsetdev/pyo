import { TerminalIcon } from "@phosphor-icons/react";
import { Group, Section } from "~/components/ui/Grouped";
import { CopyButton } from "~/components/ui/Table";

/** How to get the `pyo` command line and sign it in to this Pyo. */
export function CliInstallPanel() {
  const origin = typeof window === "undefined" ? "" : window.location.origin;
  const steps: [string, string][] = [
    ["Install", "curl -fsSL https://pyo.dev/cli.sh | sh"],
    ["Sign in", `pyo login --url ${origin}`],
    ["Deploy a folder", "pyo link && pyo deploy"],
  ];
  return (
    <Section label="Command line" icon={TerminalIcon}>
      <Group>
        {steps.map(([what, c]) => (
          <div key={c} className="flex min-h-10 items-center gap-3 px-3.5 py-2">
            <span className="w-28 shrink-0 text-[12.5px] text-muted-foreground">{what}</span>
            <code className="min-w-0 flex-1 truncate font-mono text-[12px]" title={c}>
              {c}
            </code>
            <CopyButton value={c} label={`Copy the command to ${what.toLowerCase()}`} />
          </div>
        ))}
      </Group>
    </Section>
  );
}
