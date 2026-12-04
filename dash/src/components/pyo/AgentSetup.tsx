import { CheckIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { siClaude, siGithubcopilot, siGooglegemini, siOpenai } from "simple-icons";
import { BrandMark } from "~/components/pyo/common";
import { fetchMeta } from "~/lib/pyo/backend";
import { copyText } from "~/lib/pyo/clipboard";
import { useQuery } from "~/lib/pyo/query";
import { usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";

// "Add Pyo to your agent": copies a prompt a coding agent (Claude Code,
// Codex, Gemini, Copilot…) follows to install the CLI, sign in to this Pyo
// and add its MCP server. The address is this Pyo's own, as it reports it.

/** What the agent is told to do, for the Pyo at `url`. */
export function agentPrompt(url: string) {
  return `Set up Pyo for me. Pyo is where I deploy my apps: ${url}

1. If the \`pyo\` command isn't installed, install it: curl -fsSL https://pyo.dev/cli.sh | sh
2. Sign in: pyo login --url ${url}
   It opens a browser page. Wait while I approve it there.
3. Add Pyo's MCP server so you can use its tools: ${url}/api/mcp (HTTP transport).
   In Claude Code: claude mcp add --transport http pyo ${url}/api/mcp
   Other clients: add an HTTP MCP server named "pyo" with that URL. It signs in with OAuth in the browser.
4. Run \`pyo whoami\`, then tell me which teams and projects you can see.

Docs for agents: https://pyo.dev/docs/ai-agents`;
}

const AGENTS = [siClaude, siOpenai, siGooglegemini, siGithubcopilot];

/** A pill that copies the prompt, with the agents it suits. */
export function AddToAgent() {
  const s = usePyo();
  const meta = useQuery("meta", fetchMeta);
  const [copied, setCopied] = useState(false);
  const url = (
    (meta.status === "success" ? meta.data.publicUrl : null) ||
    s.email?.publicUrl ||
    (typeof window === "undefined" ? "" : window.location.origin)
  ).replace(/\/$/, "");
  return (
    <button
      type="button"
      onClick={async () => {
        try {
          await copyText(agentPrompt(url));
          setCopied(true);
          window.setTimeout(() => setCopied(false), 2000);
          toast({ title: "Prompt copied", description: "Paste it into your coding agent." });
        } catch {
          toast({ tone: "error", title: "Couldn't copy the prompt" });
        }
      }}
      className="inline-flex h-7 items-center gap-2.5 rounded-full border border-border bg-muted pl-3 pr-2.5 text-[12px] font-medium text-foreground transition-colors hover:bg-accent"
    >
      {copied ? (
        <>
          <CheckIcon size={12} weight="bold" className="text-success" /> Prompt copied
        </>
      ) : (
        <>
          Add Pyo to your agent
          <span className="flex items-center gap-1.5" aria-hidden>
            {AGENTS.map((icon) => (
              <BrandMark key={icon.slug} icon={icon} size={13} />
            ))}
          </span>
        </>
      )}
    </button>
  );
}
