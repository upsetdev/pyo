import { RobotIcon } from "@phosphor-icons/react";
import { Group, Section } from "~/components/ui/Grouped";
import { LearnMore } from "~/components/ui/LearnMore";
import { CopyButton } from "~/components/ui/Table";

/**
 * Example prompts that change these settings through an AI agent connected
 * to Pyo's MCP server. Each names its project, service or database, so the
 * agent needs nothing else. Every prompt maps to an MCP tool.
 */
export function AgentPrompts({ prompts }: { prompts: string[] }) {
  if (!prompts.length) return null;
  return (
    <div className="xl:sticky xl:top-20 min-[1400px]:sticky min-[1400px]:top-20">
      <Section label="With an AI agent" icon={RobotIcon}>
        <Group>
          <p className="px-3.5 py-3 text-[12.5px] text-muted-foreground">
            An agent connected to Pyo's MCP server can change these settings. For example:
          </p>
          {prompts.map((p) => (
            <div key={p} className="flex items-center gap-2 px-3.5 py-2.5">
              <span className="min-w-0 flex-1 text-[12.5px]">{p}</span>
              <CopyButton value={p} label="Copy prompt" />
            </div>
          ))}
          <div className="px-3.5 py-2.5">
            <LearnMore page="mcp" />
          </div>
        </Group>
      </Section>
    </div>
  );
}

/** A service's: scale_service, set_autoscale, save_service, add_domain, restart_service. */
export const servicePrompts = (name: string) => [
  `Scale ${name} to 3 replicas.`,
  `Turn on autoscaling for ${name}, from 2 to 5 replicas.`,
  `Set LOG_LEVEL=debug on ${name} and redeploy it.`,
  `Add the domain app.example.com to ${name}.`,
  `Restart ${name}.`,
];

/** A project's: update_project, set_project_isolation, list_services. */
export const projectPrompts = (name: string) => [
  `Rename the project ${name} to ${name}-staging.`,
  `Isolate ${name}'s network, so only its own services reach them.`,
  `List the services in ${name} and their status.`,
];
