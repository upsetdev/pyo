import {
  CaretLeftIcon,
  CaretRightIcon,
  CpuIcon,
  DatabaseIcon,
  GearSixIcon,
  type Icon,
  ShareNetworkIcon,
  ShieldCheckIcon,
} from "@phosphor-icons/react";
import { AgentPrompts } from "~/components/pyo/AgentPrompts";
import { useRouterState } from "@tanstack/react-router";
import { projectPath, servicePath } from "~/lib/pyo/store";
import { AppLink } from "~/components/ui/AppLink";
import { useTeamPathname } from "~/lib/pyo/paths";
import type { ReactNode } from "react";

export type SettingsItem = { label: string; to: string; icon?: Icon; hint?: string };

/** On a phone, the first page's own address: its list shows at the plain one. */
const OPEN = "open=1";

/**
 * Settings pages with a quiet menu on the left. On a phone the menu is a
 * list of rows instead: the first page's address shows the list, each row
 * opens its page, and a page leads back to the list.
 */
export function SettingsFrame({
  items,
  children,
  prompts = [],
}: {
  items: SettingsItem[];
  children: ReactNode;
  /** Prompts that change these settings through an AI agent: beside the
   * settings on wide screens, under them on narrower ones. */
  prompts?: string[];
}) {
  const pathname = useTeamPathname();
  const search = useRouterState({ select: (r) => r.location.searchStr });
  const current = items.find((it) => it.to === pathname);
  // The list, on a phone: the settings tab itself, not a page opened from it.
  const list = pathname === items[0]?.to && !search.includes(OPEN);
  const href = (it: SettingsItem, i: number) => (i === 0 ? `${it.to}?${OPEN}` : it.to);
  return (
    <div className="grid gap-8 md:grid-cols-[180px_minmax(0,1fr)]">
      <nav aria-label="Settings" className="min-w-0 max-md:hidden">
        <ul className="flex flex-col gap-1">
          {items.map((it) => {
            const active = pathname === it.to;
            return (
              <li key={it.to}>
                <AppLink
                  href={it.to}
                  aria-current={active ? "page" : undefined}
                  className={`block rounded-md px-2.5 py-1.5 text-[13px] transition-colors ${active ? "bg-accent font-medium text-foreground" : "text-muted-foreground hover:text-foreground"}`}
                >
                  {it.label}
                </AppLink>
              </li>
            );
          })}
        </ul>
      </nav>
      {list ? (
        <nav aria-label="Settings" className="md:hidden">
          <ul className="overflow-hidden rounded-xl border border-frame-border bg-muted [&>*+*]:border-t [&>*+*]:border-divider">
            {items.map((it, i) => {
              const IconCmp = it.icon ?? GearSixIcon;
              return (
                <li key={it.to}>
                  <AppLink href={href(it, i)} className="flex items-center gap-3 px-3 py-2.5 active:bg-accent/60">
                    <span className="flex size-8 shrink-0 items-center justify-center rounded-lg bg-accent text-muted-foreground">
                      <IconCmp size={15} />
                    </span>
                    <span className="min-w-0 flex-1">
                      <span className="block text-[13.5px] font-medium text-foreground">{it.label}</span>
                      {it.hint ? (
                        <span className="block truncate text-[12px] text-muted-foreground">{it.hint}</span>
                      ) : null}
                    </span>
                    <CaretRightIcon size={14} className="shrink-0 text-muted-foreground/60" />
                  </AppLink>
                </li>
              );
            })}
          </ul>
        </nav>
      ) : (
        <div className="md:hidden">
          <AppLink href={items[0]?.to ?? ""} className="inline-flex items-center gap-1 text-[13px] text-muted-foreground">
            <CaretLeftIcon size={13} /> Settings
          </AppLink>
          {current ? <h2 className="mt-3 text-[20px] font-semibold tracking-tight">{current.label}</h2> : null}
        </div>
      )}
      <div
        className={`grid min-w-0 items-start gap-7 ${prompts.length ? "min-[1400px]:grid-cols-[minmax(0,1fr)_280px]" : ""} ${list ? "max-md:hidden" : ""}`}
      >
        <div className="min-w-0 max-w-[680px] space-y-7">{children}</div>
        <AgentPrompts prompts={prompts} />
      </div>
    </div>
  );
}

export const serviceSettingsNav = (serviceId: string): SettingsItem[] => [
  { label: "General", to: servicePath(serviceId, "settings"), icon: GearSixIcon, hint: "Name, source, deploys" },
  { label: "Networking", to: servicePath(serviceId, "networking"), icon: ShareNetworkIcon, hint: "Ports, internal address, timeout" },
  { label: "Resources", to: servicePath(serviceId, "resources"), icon: CpuIcon, hint: "CPU, memory, servers, health check" },
  { label: "Volumes", to: servicePath(serviceId, "volumes"), icon: DatabaseIcon, hint: "Storage that outlives deploys" },
  { label: "Firewall", to: servicePath(serviceId, "firewall"), icon: ShieldCheckIcon, hint: "Rules and WAF" },
];

export const projectSettingsNav = (projectId: string): SettingsItem[] => [
  { label: "General", to: projectPath(projectId, "settings"), icon: GearSixIcon, hint: "Name, details, deploy hooks" },
  { label: "Networking", to: projectPath(projectId, "networking"), icon: ShareNetworkIcon, hint: "Domains and ports" },
  { label: "Volumes", to: projectPath(projectId, "storage"), icon: DatabaseIcon, hint: "Its services' volumes" },
];
