import { CheckIcon, XIcon } from "@phosphor-icons/react";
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

/** Hidden in this browser once dismissed. */
const DISMISSED = "pyo.addToAgent.dismissed";

/**
 * A pill that copies the prompt, with the agents it suits. Hovering shows
 * what it does in a tooltip, which says so once it's copied. A small x on
 * hover dismisses it in this browser.
 */
export function AddToAgent() {
  const s = usePyo();
  const meta = useQuery("meta", fetchMeta);
  const [copied, setCopied] = useState(false);
  const [hover, setHover] = useState(false);
  const [dismissed, setDismissed] = useState(() => {
    try {
      return localStorage.getItem(DISMISSED) === "1";
    } catch {
      return false;
    }
  });
  if (dismissed) return null;
  const url = (
    (meta.status === "success" ? meta.data.publicUrl : null) ||
    s.email?.publicUrl ||
    (typeof window === "undefined" ? "" : window.location.origin)
  ).replace(/\/$/, "");
  const copy = async () => {
    try {
      await copyText(agentPrompt(url));
      setCopied(true);
      window.setTimeout(() => setCopied(false), 2000);
    } catch {
      toast({ tone: "error", title: "Couldn't copy the prompt" });
    }
  };
  const dismiss = () => {
    setDismissed(true);
    try {
      localStorage.setItem(DISMISSED, "1");
    } catch {
      // Only for this visit then.
    }
  };
  const tip = copied ? "Copied. Paste it into your agent." : "Copy a setup prompt for your AI agent";
  return (
    // As on indiwtf.com: the tooltip rises in on hover or keyboard focus,
    // and stays up while it says the prompt is copied.
    <span
      className="group/pill relative inline-flex"
      onMouseEnter={() => setHover(true)}
      onMouseLeave={() => setHover(false)}
    >
      <button
        type="button"
        onClick={() => void copy()}
        aria-label="Copy agent setup prompt"
        aria-describedby="add-to-agent-tip"
        className="inline-flex h-7 items-center gap-2.5 rounded-full border border-border/60 bg-card pl-3 pr-2.5 text-[12px] font-medium text-foreground shadow-[0_2px_3px_-1px_rgb(0_0_0/0.2)] transition-colors hover:border-primary/40 hover:bg-accent/40"
      >
        Add Pyo to your agent
        <span className="flex items-center gap-1.5" aria-hidden>
          {AGENTS.map((icon) => (
            <BrandMark key={icon.slug} icon={icon} size={13} />
          ))}
        </span>
      </button>
      <span
        id="add-to-agent-tip"
        role="status"
        className={`pointer-events-none absolute bottom-full left-1/2 z-50 mb-2 -translate-x-1/2 whitespace-nowrap rounded-md bg-foreground px-2.5 py-1 text-[11px] font-medium text-background shadow-lg transition duration-200 ease-out motion-reduce:transition-opacity ${
          copied
            ? "translate-y-0 scale-100 opacity-100"
            : "translate-y-1 scale-95 opacity-0 group-hover/pill:translate-y-0 group-hover/pill:scale-100 group-hover/pill:opacity-100 group-has-[:focus-visible]/pill:translate-y-0 group-has-[:focus-visible]/pill:scale-100 group-has-[:focus-visible]/pill:opacity-100"
        }`}
      >
        {copied ? <CheckIcon size={10} weight="bold" className="-mt-px mr-1 inline" /> : null}
        {tip}
        <span
          aria-hidden
          className="absolute left-1/2 top-full h-2 w-2 -translate-x-1/2 -translate-y-1/2 rotate-45 rounded-[1.5px] bg-foreground"
        />
      </span>
      <button
        type="button"
        onClick={dismiss}
        aria-label="Hide Add Pyo to your agent"
        className={`absolute -right-1.5 -top-1.5 flex size-4 items-center justify-center rounded-full border border-border bg-popover text-muted-foreground shadow-sm transition-opacity hover:text-foreground focus-visible:pointer-events-auto focus-visible:opacity-100 ${hover ? "opacity-100" : "pointer-events-none opacity-0"}`}
      >
        <XIcon size={8} weight="bold" />
      </button>
    </span>
  );
}
