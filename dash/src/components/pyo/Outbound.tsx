import { InfoIcon, LifebuoyIcon, LockSimpleIcon, SignOutIcon, WarningIcon } from "@phosphor-icons/react";
import { useState } from "react";
import { useTeamAdmin } from "~/components/pyo/database/NewDatabase";
import { publicIpsOf } from "~/components/pyo/Addresses";
import { Status } from "~/components/ui/Badge";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { DetailRow, Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { LearnMore } from "~/components/ui/LearnMore";
import { Select } from "~/components/ui/Select";
import { CopyButton } from "~/components/ui/Table";
import {
  OUTBOUND_STATE,
  outboundBlock,
  outboundEffect,
  outboundIps,
  outboundProblem,
  outboundServers,
  outboundShown,
  sameOutbound,
} from "~/lib/pyo/outbound";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Application, Cluster, ClusterServer, Outbound, OutboundCapability } from "~/lib/pyo/types";

const WIDTH = "w-44 sm:w-80";

/** The server a service's internet traffic leaves from, and its backup. */
export function OutboundTraffic({
  app,
  capability,
  install,
}: {
  app: Application;
  capability: OutboundCapability;
  install: Cluster["capabilities"]["agentInstall"];
}) {
  const s = usePyo();
  const admin = useTeamAdmin();
  const saved = app.outbound ?? null;
  // What's picked and not saved yet. Undefined follows the saved one.
  const [draft, setDraft] = useState<Outbound | null>();
  const [asking, setAsking] = useState(false);
  const value = draft === undefined ? saved : draft;
  const servers = outboundServers(s.servers, app.clusterId);
  const block = outboundBlock(capability, install);
  // A cluster that can't do it anymore: it can still be turned off.
  const disabled = !admin || (!!block && !saved);
  const state = outboundShown(app);
  const problem = saved && state ? outboundProblem(saved, state) : null;
  const effect = outboundEffect(app, value, s.volumes.some((v) => v.serviceId === app.id));

  const save = async () => {
    const res = await api.setServiceOutbound(app.id, value);
    if (!res) return;
    setDraft(undefined);
    toast({ tone: res.warning ? "warning" : "success", title: "Outbound traffic saved", description: res.warning });
  };
  const options = (list: ClusterServer[], current?: string) => (
    <>
      {current && !list.some((n) => n.name === current) ? <option value={current}>{current}</option> : null}
      {list.map((n) => (
        <option
          key={n.id}
          value={n.name}
          disabled={n.name !== current && (!!block || n.status !== "ready")}
        >
          {n.name}{" "}
          <span className="font-normal text-muted-foreground">
            {[n.location, n.status === "ready" ? publicIpsOf(n).v4 : "Offline"].filter(Boolean).join(", ")}
          </span>
        </option>
      ))}
    </>
  );

  return (
    <Section
      label="Outbound traffic"
      icon={SignOutIcon}
      actions={
        <>
          {state ? <Status {...OUTBOUND_STATE[state]} /> : null}
          <LearnMore page="outbound-server" />
        </>
      }
    >
      <Group>
        <Row
          icon={SignOutIcon}
          title="Leaves from"
          right={
            <Select
              aria-label="Outbound server"
              className={WIDTH}
              disabled={disabled}
              value={value?.server ?? ""}
              onChange={(e) => {
                const server = e.target.value;
                const backup = value?.backup === server ? undefined : value?.backup;
                setDraft(server ? { server, ...(backup ? { backup } : {}) } : null);
              }}
            >
              <option value="">Same server</option>
              {options(servers, value?.server)}
            </Select>
          }
        />
        {value ? (
          <Row
            icon={LifebuoyIcon}
            title="Backup"
            right={
              <Select
                aria-label="Backup server"
                className={WIDTH}
                disabled={disabled}
                value={value.backup ?? ""}
                onChange={(e) =>
                  setDraft({ server: value.server, ...(e.target.value ? { backup: e.target.value } : {}) })
                }
              >
                <option value="">None</option>
                {options(servers.filter((n) => n.name !== value.server), value.backup)}
              </Select>
            }
          />
        ) : null}
        {value ? (
          <DetailRow label={value.backup ? "IPs to allow" : "IP to allow"}>
            <span className="flex flex-wrap justify-end gap-x-3">
              {outboundIps(value, s.servers.filter((n) => n.clusterId === app.clusterId)).map(({ server, ip }) => (
                <span key={server} className="inline-flex items-center gap-1">
                  {ip ? (
                    <>
                      <span className="font-mono text-[12px]">{ip}</span>
                      <CopyButton value={ip} label={`Copy ${server}'s IP`} />
                    </>
                  ) : (
                    <span className="text-muted-foreground">{server} has no public IP</span>
                  )}
                </span>
              ))}
            </span>
          </DetailRow>
        ) : null}
      </Group>
      <Footnotes
        items={[
          ...(problem ? [{ icon: WarningIcon, text: problem }] : []),
          ...(block ? [{ icon: InfoIcon, text: block }] : []),
          ...(admin ? [] : [{ icon: LockSimpleIcon, text: "An owner or admin can change this." }]),
        ]}
      />
      {sameOutbound(value, saved) ? null : (
        <SaveBar onDiscard={() => setDraft(undefined)} onSave={() => (effect ? setAsking(true) : void save())} />
      )}
      <ConfirmDialog
        open={asking}
        onClose={() => setAsking(false)}
        onConfirm={() => void save()}
        tone="primary"
        title={value ? `Send outbound traffic from ${value.server}?` : "Turn off the outbound server?"}
        description={effect}
        confirmLabel={value ? "Save" : "Turn off"}
      />
    </Section>
  );
}
