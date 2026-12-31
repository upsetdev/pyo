import {
  BracketsCurlyIcon,
  ChartLineUpIcon,
  CloudArrowUpIcon,
  CreditCardIcon,
  CubeIcon,
  GaugeIcon,
  GitPullRequestIcon,
  GlobeIcon,
  HardDriveIcon,
  HardDrivesIcon,
  ListMagnifyingGlassIcon,
  NetworkIcon,
  PlugsConnectedIcon,
  PulseIcon,
  PuzzlePieceIcon,
  RocketLaunchIcon,
  SlidersHorizontalIcon,
  type Icon,
} from "@phosphor-icons/react";
import { useContext, useState } from "react";
import { projectSettingsNav, serviceSettingsNav, type SettingsItem } from "~/components/pyo/SettingsFrame";
import { AppLink } from "~/components/ui/AppLink";
import { RouteTabs, activeRouteTab } from "~/components/ui/Table";
import { fetchMeta } from "~/lib/pyo/backend";
import { CLUSTER_TABS, useTeamPathname } from "~/lib/pyo/paths";
import { useQuery } from "~/lib/pyo/query";
import {
  clusterByRef,
  clusterSummary,
  currentTeam,
  databaseHref,
  isDbSection,
  isTeamAdmin,
  projectByRef,
  projectPath,
  roleIn,
  serviceByRef,
  servicePath,
  usePyo,
  type PyoState,
} from "~/lib/pyo/store";
import { databaseTabs, routeTabs, serviceTabs } from "~/lib/pyo/tabs";
import { NAV_ICON_WEIGHT, navIconClass, navItemClass } from "./nav";
import { SidebarOpen } from "./sidebarOpen";

// The pages of one project, service, database or cluster, and of the team's
// settings. They're a second column in the sidebar, and tabs on the page where
// the sidebar isn't shown (small screens, or hidden).

export type Section = {
  /** What the menu lists, for screen readers. */
  label: string;
  /** The item's name. */
  name: string;
  tabs: SectionTab[];
  /** The pages behind its Settings tab: the menu lists them in the tab's place. */
  settings?: SettingsItem[];
};
type SectionTab = { label: string; to: string; icon?: Icon; exact?: boolean; count?: number; also?: string[] };

/** Pages under /clusters that aren't a cluster. */
const CLUSTER_LISTS = ["new", "workloads", "networking", "storage"];

/** The section a team-relative path is in. */
export function useSection(pathname: string): Section | null {
  const s = usePyo();
  const meta = useQuery("meta", fetchMeta);
  return sectionOf(pathname, s, meta.status === "success" ? meta.data.features : []);
}

function sectionOf(pathname: string, s: PyoState, features: string[]): Section | null {
  const [a, b, c] = pathname.split("/").filter(Boolean);
  if (!a) return null;
  if (a === "settings")
    return {
      label: "Team settings",
      name: currentTeam(s)?.name ?? "Team",
      tabs: [
        { label: "Settings", to: "/settings", exact: true },
        { label: "Observability", to: "/settings/observability" },
        // On a Pyo that bills, for owners and admins, as in the main menu.
        ...(features.includes("billing") && isTeamAdmin(roleIn(s))
          ? [{ label: "Billing", to: "/settings/billing" }]
          : []),
      ],
    };
  if (isDbSection(a)) {
    const d = s.databases.find((x) => x.id === b && x.teamId === s.currentTeamId);
    return d
      ? { label: "Database sections", name: d.name, tabs: routeTabs(databaseTabs(d), databaseHref(d.engine, d.id)) }
      : null;
  }
  if (a === "clusters") {
    const cluster = b && !CLUSTER_LISTS.includes(b) ? clusterByRef(s, b) : undefined;
    if (!cluster) return null;
    const base = `/clusters/${cluster.name}`;
    const sum = clusterSummary(s, cluster);
    return {
      label: "Cluster sections",
      name: cluster.name,
      tabs: [
        { label: "Overview", to: base, exact: true },
        {
          label: "Servers",
          to: `${base}/servers`,
          count: sum.servers,
          // A server's own page is /clusters/<cluster>/<server>.
          also: c && !CLUSTER_TABS.includes(c) ? [pathname] : undefined,
        },
        { label: "Workloads", to: `${base}/workloads`, count: sum.workloads },
        { label: "Networking", to: `${base}/networking` },
        { label: "Storage", to: `${base}/storage` },
        { label: "Settings", to: `${base}/settings` },
      ],
    };
  }
  const project = projectByRef(s, a);
  if (!project || project.teamId !== s.currentTeamId) return null;
  const app = b ? serviceByRef(s, a, b) : undefined;
  if (app) {
    const base = servicePath(app.id, "", s);
    // A split's new version is listed with them.
    const deployments = s.deployments.filter(
      (d) => d.serviceId === app.id || d.serviceId === app.split?.newServiceId,
    ).length;
    return {
      label: "Service sections",
      name: app.name,
      tabs: routeTabs(serviceTabs(app), base).map((t) =>
        t.to === `${base}/deployments` && deployments ? { ...t, count: deployments } : t,
      ),
      settings: serviceSettingsNav(app.id),
    };
  }
  const base = projectPath(project.id, "", s);
  return {
    label: "Project sections",
    name: project.name,
    tabs: [
      { label: "Overview", to: base, exact: true, also: [`${base}/services`] },
      { label: "Deployments", to: `${base}/deployments` },
      { label: "Settings", to: `${base}/settings`, also: [`${base}/networking`, `${base}/storage`] },
    ],
    settings: projectSettingsNav(project.id),
  };
}

/** The section's pages as tabs, where the sidebar doesn't list them. */
export function SectionTabs({ pill }: { pill?: boolean }) {
  const section = useSection(useTeamPathname());
  const inSidebar = useContext(SidebarOpen);
  if (!section) return null;
  return (
    <div className={inSidebar ? "lg:hidden" : undefined}>
      <RouteTabs pill={pill} label={section.label} tabs={section.tabs} />
    </div>
  );
}

const ICONS: Record<string, Icon> = {
  Overview: GaugeIcon,
  Deployments: RocketLaunchIcon,
  Logs: ListMagnifyingGlassIcon,
  Environment: BracketsCurlyIcon,
  Domains: GlobeIcon,
  Previews: GitPullRequestIcon,
  Settings: SlidersHorizontalIcon,
  Connect: PlugsConnectedIcon,
  Analytics: ChartLineUpIcon,
  Backups: CloudArrowUpIcon,
  Extensions: PuzzlePieceIcon,
  Servers: HardDrivesIcon,
  Workloads: CubeIcon,
  Networking: NetworkIcon,
  Storage: HardDriveIcon,
  Observability: PulseIcon,
  Billing: CreditCardIcon,
};

/** The sidebar's second column: the item's name, then its pages. */
export function SectionNav({ section, slideIn }: { section: Section; slideIn: boolean }) {
  // Only as it opens, not when a later render says otherwise.
  const [enter] = useState(slideIn ? "nav-from-right" : "");
  // The settings pages join the list, the general ones last as Settings.
  const [general, ...others] = section.settings ?? [];
  const pages: SectionTab[] = general
    ? [...section.tabs.filter((t) => t.label !== "Settings"), ...others, { label: "Settings", to: general.to }]
    : section.tabs;
  const active = activeRouteTab(pages, useTeamPathname());
  const link = (t: SectionTab) => {
    const Icon = t.icon ?? ICONS[t.label];
    const on = t.to === active;
    return (
      <li key={t.to}>
        <AppLink
          href={t.to}
          activeOptions={{ exact: true }}
          aria-current={on ? "page" : undefined}
          className={navItemClass(on)}
        >
          {Icon ? <Icon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(on)} /> : null}
          {t.label}
          {t.count !== undefined ? (
            <span className="ml-auto text-[12px] tabular-nums text-muted-foreground">{t.count}</span>
          ) : null}
        </AppLink>
      </li>
    );
  };
  return (
    <nav
      aria-label={section.label}
      className="scrollbar-none min-w-0 flex-1 overflow-y-auto border-l border-shell-border px-3 pb-10 pt-4"
    >
      <div className={enter}>
        <p title={section.name} className="mb-2 truncate px-2.5 text-[13.5px] font-semibold leading-[34px]">
          {section.name}
        </p>
        <ul className="flex flex-col gap-1">{pages.map(link)}</ul>
      </div>
    </nav>
  );
}
