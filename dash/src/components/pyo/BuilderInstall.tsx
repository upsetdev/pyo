import { CheckCircleIcon, CircleNotchIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { Button } from "~/components/ui/Button";
import { Dialog } from "~/components/ui/Dialog";
import { CopyButton } from "~/components/ui/Table";
import { api, type BuilderCommand, usePyo } from "~/lib/pyo/store";
import type { Builder } from "~/lib/pyo/types";

/**
 * The one command that joins a new server to a cluster as a
 * build-only server, and whether its builder is up yet.
 */
export function BuilderInstall({
  builderId,
  made: { command, scriptUrl: script, tailscale },
}: {
  builderId: string;
  made: BuilderCommand;
}) {
  const b = usePyo().builders.find((x) => x.id === builderId);
  const ready = b?.status === "ready";
  return (
    <div className="space-y-3 text-[13px]">
      <p className="text-muted-foreground">
        Run this on the machine. It joins the cluster as a
        build-only server. Works for an hour.{" "}
        {script ? (
          <a
            href={script}
            target="_blank"
            rel="noreferrer"
            className="font-medium text-primary hover:text-primary/80"
          >
            View the script
          </a>
        ) : null}
      </p>
      <div className="flex items-start gap-2 rounded-xl border border-frame-border bg-foreground/[0.04] p-3">
        <code className="min-w-0 flex-1 whitespace-pre-wrap break-all font-mono text-[11.5px] leading-[18px]">
          {command}
        </code>
        <CopyButton value={command} label="Copy command" />
      </div>
      {!tailscale ? (
        <p className="text-[12.5px] text-warning">
          No Tailscale key saved: the machine must reach Pyo already, or run it
          with <span className="font-mono">TS_AUTHKEY=tskey-auth-…</span>. You
          can save one in Integrations, under Tailscale.
        </p>
      ) : null}
      <div className="flex items-center gap-2 rounded-xl border border-frame-border bg-foreground/[0.04] px-3 py-2.5">
        {ready ? (
          <>
            <CheckCircleIcon size={16} weight="fill" className="text-success" />
            <span>
              <span className="font-medium">{b.name}</span> is connected
              {b.info.hostname ? ` from ${b.info.hostname}` : ""}.
            </span>
          </>
        ) : (
          <>
            <CircleNotchIcon
              size={16}
              className="animate-spin text-muted-foreground"
            />
            <span className="text-muted-foreground">
              Waiting for {b?.name ?? "the builder"} to connect…
            </span>
          </>
        )}
      </div>
    </div>
  );
}

/** A fresh install command for a builder on a new server; the old token stops working. */
export function BuilderCommandDialog({
  builder,
  open,
  onClose,
}: {
  builder: Builder | null;
  open: boolean;
  onClose: () => void;
}) {
  const [made, setMade] = useState<BuilderCommand | null>(null);
  const [busy, setBusy] = useState(false);
  const close = () => {
    setMade(null);
    onClose();
  };
  return (
    <Dialog
      open={open}
      onClose={close}
      width="max-w-2xl"
      title={`Install command for ${builder?.name ?? "builder"}`}
      description={
        made
          ? undefined
          : "No builds until you run the new command."
      }
      onSubmit={
        made || !builder
          ? undefined
          : async () => {
              setBusy(true);
              const c = await api.rotateBuilderToken(builder.id);
              setBusy(false);
              if (c) setMade(c);
            }
      }
      footer={
        made ? (
          <Button size="sm" variant="secondary" onClick={close}>
            Close
          </Button>
        ) : (
          <>
            <Button variant="ghost" size="sm" onClick={close}>
              Cancel
            </Button>
            <Button type="submit" size="sm" disabled={busy}>
              {busy ? "Preparing…" : "Get a new command"}
            </Button>
          </>
        )
      }
    >
      {made && builder ? (
        <BuilderInstall builderId={builder.id} made={made} />
      ) : null}
    </Dialog>
  );
}
