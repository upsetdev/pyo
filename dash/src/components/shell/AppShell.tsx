import { Unreachable } from "~/components/shell/Unreachable";
import { clearSessionHint } from "~/lib/pyo/sessionHint";
import { fetchMeta } from "~/lib/pyo/backend";
import { useQuery } from "~/lib/pyo/query";
import {
  ArrowLeftIcon,
  FileCodeIcon,
  BellIcon,
  CubeIcon,
  DesktopIcon,
  ArrowSquareInIcon,
  GearSixIcon,
  GlobeIcon,
  HardDrivesIcon,
  DatabaseIcon,
  KeyIcon,
  ListIcon,
  MoonIcon,
  PlugsConnectedIcon,
  RocketLaunchIcon,
  SignOutIcon,
  SunIcon,
  UserCircleIcon,
  type Icon,
} from "@phosphor-icons/react";
import { SidebarIcon } from "./SidebarIcon";
import { ProjectIcon } from "~/components/ui/ProjectIcon";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import {
  currentSlug,
  useTeamPathname,
  CLUSTER_TABS,
  opensInstallationSettings,
  SETTINGS_PAGES,
} from "~/lib/pyo/paths";
import { AppLink } from "~/components/ui/AppLink";
import { Tooltip } from "~/components/ui/Tooltip";
import { UserAvatar } from "~/components/ui/UserAvatar";
import { Fragment, useEffect, useRef, useState, type ReactNode } from "react";
import { Logo } from "~/components/site/Logo";
import { useTheme } from "~/components/site/ThemeProvider";
import { Badge, Dot, LabelRow } from "~/components/ui/Badge";
import { Menu } from "~/components/ui/Menu";
import { NewButton } from "~/components/ui/NewButton";
import { NewDomainDialog } from "~/components/pyo/NewDomainDialog";
import { useUpdateAvailable } from "~/components/pyo/UpdateSettings";
import { UpdateNotice } from "~/components/pyo/UpdateNotice";
import { Toaster } from "~/components/ui/Toaster";
import { timeAgo } from "~/lib/pyo/format";
import { auth } from "~/lib/pyo/backend";
import {
  deploymentPath,
  activityIn,
  api,
  sandboxServersIn,
  clusterByRef,
  resetState,
  isMuted,
  topicOf,
  clusterRef,
  type PyoState,
  serverByRef,
  usePyo,
  serviceByRef,
  getState,
  projectByRef,
  projectPath,
  servicePath,
  DB_SECTION_LABEL,
  isDbSection,
  roleIn,
} from "~/lib/pyo/store";
import { TeamSwitcher } from "./TeamSwitcher";
import { SectionNav, useSection, type Section } from "./section";
import { SidebarOpen } from "./sidebarOpen";
import { CrumbSwitcher, type Switcher } from "./CrumbSwitcher";
import { CaretDownIcon } from "@phosphor-icons/react";
import { NAV_GROUPS, NAV_ICON_WEIGHT, NAV_LABEL, currentHref, navChildClass, navIconClass, navItemClass, navLinks, type NavItem } from "./nav";

// Dashboard frame: a flat left sidebar (team, New deploy, sections), a
// slim top bar with the trail and account menus, then the content.

export function AppShell({ children }: { children: ReactNode }) {
  // Team-relative ("/projects"), so nav and trail logic ignore the slug.
  const pathname = useTeamPathname();
  const s = usePyo();
  const [drawerOpen, setDrawerOpen] = useState(false);
  const crumbs = crumbsFor(pathname, s);
  const section = useSection(pathname);

  useEffect(() => setDrawerOpen(false), [pathname]);
  // Deploying gets the whole screen: the sidebar steps aside on /deploy pages
  // and comes back elsewhere. The header button overrides it until you move
  // between the two.
  const focus = pathname === "/deploy" || pathname.startsWith("/deploy/");
  const [sidebarPinned, setSidebarPinned] = useState<boolean | null>(null);
  useEffect(() => setSidebarPinned(null), [focus]);
  const sidebarOpen = sidebarPinned ?? !focus;
  useEffect(() => {
    if (!drawerOpen) return;
    const onKey = (e: KeyboardEvent) =>
      e.key === "Escape" && setDrawerOpen(false);
    document.addEventListener("keydown", onKey);
    return () => document.removeEventListener("keydown", onKey);
  }, [drawerOpen]);

  // Onboarding is one job, start to finish: no sidebar and no top bar.
  if (pathname === "/onboarding")
    return (
      <div data-ready className="min-h-dvh w-full bg-canvas text-foreground">
        <Unreachable />
        <main id="main" className="min-w-0">
          {children}
        </main>
        <Toaster />
      </div>
    );

  return (
    <div data-ready className="min-h-dvh w-full bg-sidebar text-foreground">
      <a
        href="#main"
        className="sr-only focus:not-sr-only focus:fixed focus:left-4 focus:top-3 focus:z-[60] focus:rounded-md focus:bg-card focus:px-3 focus:py-2 focus:text-[13px]"
      >
        Skip to content
      </a>

      <aside
        aria-hidden={!sidebarOpen || undefined}
        className={`hidden border-r border-shell-border bg-sidebar transition-[translate,width] duration-300 ease-out lg:fixed lg:inset-y-0 lg:left-0 lg:z-40 lg:flex lg:flex-col ${section ? "lg:w-[280px]" : "lg:w-60"} ${sidebarOpen ? "" : "lg:pointer-events-none lg:-translate-x-full"}`}
      >
        <Sidebar pathname={pathname} section={section} />
      </aside>

      {/* Mobile drawer: always rendered so the slide runs both ways; inert while closed. */}
      <div
        className={`fixed inset-0 z-50 lg:hidden ${drawerOpen ? "" : "pointer-events-none"}`}
        inert={!drawerOpen}
      >
        <div
          aria-hidden
          onClick={() => setDrawerOpen(false)}
          className={`absolute inset-0 bg-black/50 transition-opacity duration-200 ${drawerOpen ? "opacity-100" : "opacity-0"}`}
        />
        <aside
          aria-label="Navigation"
          className={`absolute inset-y-0 left-0 flex w-64 max-w-[85vw] flex-col border-r border-shell-border bg-sidebar transition-transform duration-200 ${drawerOpen ? "translate-x-0 shadow-2xl" : "-translate-x-full"}`}
        >
          {/* Closes on a tap outside it or Escape: the team switcher gets the row. */}
          <Sidebar pathname={pathname} />
        </aside>
      </div>

      <div
        className={`flex min-h-dvh min-w-0 flex-col transition-[padding] duration-300 ease-out ${sidebarOpen ? (section ? "lg:pl-[280px]" : "lg:pl-60") : "lg:pl-0"}`}
      >
        <div className="flex min-h-dvh min-w-0 flex-1 flex-col bg-canvas">
          <Unreachable />
          <header className="sticky top-0 z-30 flex h-14 shrink-0 items-center gap-2 border-b border-shell-border bg-canvas/85 px-4 backdrop-blur md:px-8">
            <button
              type="button"
              onClick={() => setDrawerOpen(true)}
              aria-label="Open navigation"
              aria-expanded={drawerOpen}
              className="-ml-1.5 inline-flex h-8 w-8 items-center justify-center rounded-full text-foreground hover:bg-accent lg:hidden"
            >
              <ListIcon size={16} />
            </button>
            <button
              type="button"
              onClick={() => setSidebarPinned(!sidebarOpen)}
              aria-label={sidebarOpen ? "Hide sidebar" : "Show sidebar"}
              aria-pressed={sidebarOpen}
              title={sidebarOpen ? "Hide sidebar" : "Show sidebar"}
              className="-ml-1.5 mr-2 hidden h-8 w-8 items-center justify-center rounded-full text-muted-foreground hover:bg-accent hover:text-foreground lg:inline-flex"
            >
              <SidebarIcon />
            </button>
            <div className="min-w-0 flex-1">
              {crumbs.length ? <Trail crumbs={crumbs} /> : null}
            </div>
            <div className="flex shrink-0 items-center gap-3">
              <NewMenu />
              <Notifications />
              <ProfileMenu />
            </div>
          </header>
          <main id="main" className="min-w-0 flex-1">
            <SidebarOpen value={sidebarOpen}>{children}</SidebarOpen>
          </main>
        </div>
      </div>
      <Toaster />
    </div>
  );
}

/** On /profile, the settings pages (/backups, /email…), /api-keys and /mcp (outside any team): back to the team, then the account's own pages. */

/** The account's sidebar: back to the team, then profile, settings and developer pages. */
function AccountNav({
  pathname,
  rail,
  className = "",
}: {
  pathname: string;
  /** As icons, beside the settings pages. */
  rail: boolean;
  className?: string;
}) {
  const s = usePyo();
  const team = s.teams.find((t) => t.id === s.currentTeamId);
  const updateAvailable = useUpdateAvailable();
  const item = (
    to: "/profile" | "/settings" | "/api-keys" | "/mcp",
    label: string,
    Icon: Icon,
    dot = false,
  ) => {
    const active =
      pathname === to ||
      pathname.startsWith(`${to}/`) ||
      // The settings pages sit at the root (/backups, /email).
      (to === "/settings" &&
        SETTINGS_PAGES.some((p) => pathname === p || pathname.startsWith(`${p}/`)));
    const link = (
      <Link
        to={to}
        aria-current={active ? "page" : undefined}
        className={`${navItemClass(active)} ${rail ? RAIL : ""}`}
      >
        <Icon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(active)} />
        <span className="whitespace-nowrap">{label}</span>
        {dot && !rail ? (
          <span
            className="ml-auto h-1.5 w-1.5 rounded-full bg-info"
            role="img"
            aria-label="Update available"
          />
        ) : null}
      </Link>
    );
    return <li>{rail ? <RailTip label={label}>{link}</RailTip> : link}</li>;
  };
  const back = team ? (
    <AppLink href="/" aria-label={`Back to ${team.name}`} className={`${navItemClass(false)} ${rail ? RAIL : ""}`}>
      <ArrowLeftIcon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(false)} />
      Overview
    </AppLink>
  ) : null;
  return (
    <nav
      className={`scrollbar-none flex flex-col overflow-y-auto px-3 pb-10 pt-4 ${rail ? "w-[60px] shrink-0" : "flex-1"} ${className}`}
      aria-label="Account"
    >
      <ul className="flex flex-col gap-1">
        {/* Back to the team: a link like the others, to its Overview. */}
        {team ? (
          <li>{rail ? <RailTip label={`Back to ${team.name}`}>{back}</RailTip> : back}</li>
        ) : null}
        {item("/profile", "Profile", UserCircleIcon)}
        {opensInstallationSettings(s.user)
          ? item("/settings", "Settings", GearSixIcon, updateAvailable)
          : null}
      </ul>
      <p className={`mt-8 ${NAV_LABEL} ${rail ? "invisible w-0" : ""}`}>Developers</p>
      <ul className="flex flex-col gap-1">
        {item("/api-keys", "API keys", KeyIcon)}
        {item("/mcp", "MCP", PlugsConnectedIcon)}
      </ul>
    </nav>
  );
}

/**
 * Which menu the sidebar showed last. The shell remounts between team and
 * account pages, so this lives outside React: the menu slides in only when
 * it actually switches, not on every page load.
 */
let lastMenu: "team" | "account" | null = null;

function Sidebar({
  pathname,
  section = null,
}: {
  pathname: string;
  /** In a project, service, database, cluster or settings: the menu as icons, its pages beside it. */
  section?: Section | null;
}) {
  // On pages outside a team (/profile, /backups) no team link is current.
  const inTeam = !!(useParams({ strict: false }) as { team?: string }).team;
  const menu = inTeam ? "team" : "account";
  // Going into settings or the account slides in from the right; back out, from the left.
  const [enter] = useState(() =>
    lastMenu && lastMenu !== menu
      ? menu === "team"
        ? "nav-from-left"
        : "nav-from-right"
      : "",
  );
  useEffect(() => {
    lastMenu = menu;
  }, [menu]);
  // Hosted-only items (billing) show when the API turns them on.
  const meta = useQuery("meta", fetchMeta);
  const features = meta.status === "success" ? meta.data.features : [];
  const s = usePyo();
  const teamAdmin = ["owner", "admin"].includes(roleIn(s) ?? "");
  // A project's or service's pages (/<project>/...) count as Projects.
  const inProject = !!projectByRef(s, pathname.split("/").filter(Boolean)[0] ?? "");
  const items = navLinks(NAV_GROUPS.flatMap((g) => g.items));
  // A database's pages (/postgres/<id>/...) light up its engine's list.
  const current = inProject ? "/projects" : currentHref(items, pathname);
  // One collapsible item open at a time: the one whose page is showing,
  // else the one opened last. Opening one closes the other.
  const groupOf = (href?: string) =>
    NAV_GROUPS.flatMap((g) => g.items).find((it) => it.children?.some((c) => c.href === href))?.label ?? null;
  const [openGroup, setOpenGroup] = useState<string | null>(
    () => groupOf(current) ?? (typeof window === "undefined" ? null : loadOpen()),
  );
  const showGroup = (label: string | null) => {
    setOpenGroup(label);
    try {
      localStorage.setItem(OPEN_KEY, JSON.stringify(label ? [label] : []));
    } catch {
      // Private windows: remembered for now only.
    }
  };
  useEffect(() => {
    const here = groupOf(current);
    if (here) showGroup(here);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [current]);
  // The column slides in when you open an item, not on the first load.
  const hadSection = useRef(!!section);
  useEffect(() => {
    hadSection.current = !!section;
  });
  const link = (item: NavItem) => {
    if (section) return <RailLink key={item.label} item={item} current={current} />;
    if (item.children)
      return (
        <NavGroup
          key={item.label}
          item={item}
          current={current}
          open={openGroup === item.label}
          onToggle={() => showGroup(openGroup === item.label ? null : item.label)}
        />
      );
    const active = item.href === current;
    const Icon = item.icon;
    return (
      <li key={item.href}>
        <AppLink href={item.href} activeOptions={{ exact: true }} aria-current={active ? "page" : undefined} className={navItemClass(active)}>
          <Icon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(active)} />
          {item.label}
        </AppLink>
      </li>
    );
  };
  return (
    <>
      {/* Mark, then the team it's showing: "D / Acme". The mark sits
          over the nav icons (both centered 30px in). */}
      <div className={`flex h-14 shrink-0 items-center border-b px-3 ${section ? "border-shell-border" : "border-transparent"}`}>
        <AppLink
          href="/"
          aria-label="Pyo overview"
          className="flex h-8 shrink-0 items-center rounded-md px-[7px] transition-opacity hover:opacity-80"
        >
          <Logo showName={false} />
        </AppLink>
        <svg
          aria-hidden
          viewBox="0 0 12 20"
          className="h-5 w-3 shrink-0 text-border"
        >
          <path
            d="M9 2 3 18"
            stroke="currentColor"
            strokeWidth="1.5"
            strokeLinecap="round"
          />
        </svg>
        <div className="ml-1 flex h-8 min-w-0 flex-1 items-center">
          <TeamSwitcher />
        </div>
      </div>
      <div className="flex min-h-0 flex-1">
        {!inTeam ? (
          <AccountNav pathname={pathname} rail={!!section} className={enter} />
        ) : (
          <nav
            className={`scrollbar-none flex flex-col overflow-y-auto px-3 pb-10 pt-4 ${section ? "w-[60px] shrink-0" : "flex-1"} ${enter}`}
            aria-label="Main"
          >
            <div className="space-y-8">
              {NAV_GROUPS.map((g, i) => (
                <div key={i}>
                  {/* Beside a section its line stays empty, so the icons don't move. */}
                  {g.label ? <p className={`${NAV_LABEL} ${section ? "invisible w-0" : ""}`}>{g.label}</p> : null}
                  <ul className="flex flex-col gap-1">{g.items.filter((it) => (!it.feature || features.includes(it.feature)) && (!it.admin || teamAdmin)).map(link)}</ul>
                </div>
              ))}
            </div>
          </nav>
        )}
        {section ? <SectionNav section={section} slideIn={!hadSection.current || !!enter} /> : null}
      </div>
      {/* Nothing until the API says whether Pyo is hosted (updates are ours there). */}
      <UpdateNotice
        managed={meta.status !== "success" || features.includes("managed")}
      />
    </>
  );
}

const OPEN_KEY = "pyo:nav-open";
/** The collapsible item left open last, if any. */
const loadOpen = (): string | null => {
  try {
    const saved = JSON.parse(localStorage.getItem(OPEN_KEY) ?? "[]");
    return Array.isArray(saved) && typeof saved.at(-1) === "string" ? saved.at(-1) : null;
  } catch {
    return null;
  }
};

/** A menu link beside a section's pages: only its icon shows. */
const RAIL = "w-9 overflow-hidden";
/** Its name, on hover. */
const RailTip = ({ label, children }: { label: string; children: ReactNode }) => (
  <Tooltip content={label} side="right" focusable={false} className="rounded-lg">
    {children}
  </Tooltip>
);

/** A menu item as its icon, beside a section's pages. A group opens its first page. */
function RailLink({ item, current }: { item: NavItem; current?: string }) {
  const here = item.children?.find((c) => c.href === current)?.href;
  const active = !!here || item.href === current;
  const Icon = item.icon;
  return (
    <li>
      <RailTip label={item.label}>
        <AppLink
          href={here ?? item.children?.[0].href ?? item.href}
          activeOptions={{ exact: true }}
          aria-current={active ? "page" : undefined}
          className={`${navItemClass(active)} ${RAIL}`}
        >
          <Icon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(active)} />
          <span className="whitespace-nowrap">{item.label}</span>
        </AppLink>
      </RailTip>
    </li>
  );
}

/** A collapsible menu item. The sidebar keeps one open at a time. */
function NavGroup({
  item,
  current,
  open,
  onToggle,
}: {
  item: NavItem;
  current?: string;
  open: boolean;
  onToggle: () => void;
}) {
  const children = item.children ?? [];
  const within = children.some((c) => c.href === current);
  const Icon = item.icon;
  const id = `nav-${item.label.toLowerCase().replace(/\W+/g, "-")}`;
  return (
    <li>
      <button
        type="button"
        aria-expanded={open}
        aria-controls={id}
        onClick={onToggle}
        className={`${navItemClass(false)} w-full`}
      >
        <Icon size={16} weight={NAV_ICON_WEIGHT} aria-hidden className={navIconClass(within)} />
        {item.label}
        <CaretDownIcon
          size={12}
          aria-hidden
          className={`ml-auto text-muted-foreground transition-transform duration-200 ease-out ${open ? "" : "-rotate-90"}`}
        />
      </button>
      <div
        inert={!open}
        className={`grid transition-[grid-template-rows,opacity] duration-200 ease-out ${open ? "grid-rows-[1fr] opacity-100" : "grid-rows-[0fr] opacity-0"}`}
      >
        <div className="min-h-0 overflow-hidden">
          <ul id={id} className="ml-[17px] mt-1 flex flex-col gap-0.5 border-l border-border pl-2.5">
            {children.map((c) => {
              const active = c.href === current;
              return (
                <li key={c.href}>
                  <AppLink href={c.href} activeOptions={{ exact: true }} aria-current={active ? "page" : undefined} className={navChildClass(active)}>
                    {c.label}
                  </AppLink>
                </li>
              );
            })}
          </ul>
        </div>
      </div>
    </li>
  );
}

type Crumb = { label: string; href: string; switcher?: Switcher };

function Trail({ crumbs }: { crumbs: Crumb[] }) {
  const lastIdx = crumbs.length - 1;
  // Narrow screens keep the last crumb, plus the nearest one with a switcher
  // so switching stays one tap away.
  const pinned = crumbs.findLastIndex((c) => c.switcher);
  const narrow = (i: number) => i === lastIdx || i === pinned;
  return (
    <nav aria-label="Breadcrumb">
      <ol className="flex min-w-0 flex-nowrap items-center gap-1.5 whitespace-nowrap text-[13px]">
        {crumbs.map((c, i) => {
          const last = i === lastIdx;
          return (
            <Fragment key={c.href + i}>
              {i > 0 ? (
                <li
                  aria-hidden
                  className={`shrink-0 select-none px-0.5 text-muted-foreground/45 ${narrow(i) && narrow(i - 1) ? "block" : "hidden md:block"}`}
                >
                  /
                </li>
              ) : null}
              <li
                className={`flex min-w-0 items-center ${last ? "" : `max-w-[14rem] ${narrow(i) ? "flex" : "hidden md:flex"}`}`}
              >
                {last && c.switcher ? (
                  // The current page: the whole crumb opens its menu.
                  <CrumbSwitcher switcher={c.switcher} name={c.label} whole />
                ) : last ? (
                  <span
                    aria-current="page"
                    title={c.label}
                    className="block min-w-0 truncate px-1.5 py-1 text-foreground"
                  >
                    {c.label}
                  </span>
                ) : (
                  <AppLink
                    href={c.href}
                    title={c.label}
                    className="block min-w-0 truncate rounded-md px-1.5 py-1 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                  >
                    {c.label}
                  </AppLink>
                )}
                {c.switcher && !last ? (
                  <CrumbSwitcher switcher={c.switcher} name={c.label} />
                ) : null}
              </li>
            </Fragment>
          );
        })}
      </ol>
    </nav>
  );
}

const TAB_LABELS: Record<string, string> = {
  mtls: "Mutual TLS",
  firewall: "Firewall",
  connect: "Connect",
  extensions: "Extensions",
  terminal: "Terminal",
  "cron-jobs": "Cron jobs",
  security: "Security",
  backups: "Backups",
  billing: "Billing",
  email: "Email",
  github: "GitHub",
  updates: "Updates",
  clusters: "Clusters",
  servers: "Servers",
  services: "Services",
  deployments: "Deployments",
  analytics: "Analytics",
  observability: "Observability",
  networking: "Networking",
  storage: "Volumes",
  volumes: "Volumes",
  settings: "Settings",
  logs: "Logs",
  traffic: "Traffic",
  domains: "Domains",
  env: "Environment",
  resources: "Resources",
  workloads: "Workloads",
  members: "Members",
  integrations: "Integrations",
  notifications: "Notifications",
  "audit-log": "Audit log",
  "api-keys": "API keys",
  mcp: "MCP",
  profile: "Profile",
};

/** Trail for the current path, resolving ids to names from the store. */
export function crumbsFor(pathname: string, s: PyoState): Crumb[] {
  const [a, b, c, d] = pathname.split("/").filter(Boolean);
  const out: Crumb[] = [];
  if (!a) return [{ label: "Overview", href: "/" }];
  if (a === "projects") {
    out.push({ label: "Projects", href: "/projects" });
    if (b === "new") out.push({ label: "New project", href: pathname });
  } else if (a === "deployments") {
    // A deployment's own page, for one whose service was deleted. Links to
    // one with a service forward there, so this mostly shows Projects / id.
    out.push({ label: "Projects", href: "/projects" });
    if (b) {
      const dep = s.deployments.find((x) => x.id === b);
      const app = dep && s.services.find((x) => x.id === dep.serviceId);
      const p = app && s.projects.find((x) => x.id === app.projectId);
      if (p)
        out.push({
          label: p.name,
          href: projectPath(p.id, "", s),
          switcher: { kind: "project", id: p.id, tab: "" },
        });
      if (app)
        out.push({
          label: app.name,
          href: servicePath(app.id, "deployments", s),
          switcher: { kind: "service", id: app.id, tab: "deployments" },
        });
      out.push({ label: b, href: pathname });
    }
  } else if (a === "builders") {
    out.push({ label: "Builders", href: "/builders" });
    if (b)
      out.push({
        label: s.builders.find((x) => x.id === b)?.name ?? b,
        href: pathname,
      });
  } else if (a === "sandboxes") {
    // Sandboxes / sbx_… , Sandboxes / Templates.
    out.push({ label: "Sandboxes", href: "/sandboxes" });
    if (b === "templates") out.push({ label: "Templates", href: pathname });
    else if (b === "new") out.push({ label: "New sandbox", href: pathname });
    else if (b === "servers") out.push({ label: "Add server", href: pathname });
    else if (b) out.push({ label: b, href: pathname });
  } else if (isDbSection(a)) {
    // Postgres / main / Connect.
    out.push({ label: DB_SECTION_LABEL[a], href: `/${a}` });
    const db = s.databases?.find((d) => d.id === b);
    if (b === "new") out.push({ label: "New database", href: pathname });
    else if (b) {
      out.push({
        label: db?.name ?? b,
        href: `/${a}/${b}`,
        ...(db ? { switcher: { kind: "database" as const, id: db.id, tab: c ?? "" } } : {}),
      });
      if (c) out.push({ label: TAB_LABELS[c] ?? c, href: pathname });
    }
  } else if (a === "deploy") {
    out.push({ label: "New deploy", href: pathname });
  } else if (a === "clusters") {
    // Clusters / prod-fsn1 / fsn1-worker-1 (a server is /clusters/<cluster>/<server>).
    out.push({ label: "Clusters", href: "/clusters" });
    const SECTIONS: Record<string, string> = {
      new: "Add cluster",
      workloads: "Workloads",
      networking: "Networking",
      storage: "Volumes",
    };
    if (b && SECTIONS[b]) out.push({ label: SECTIONS[b], href: pathname });
    else if (b) {
      const cluster = clusterByRef(s, b);
      // Past the cluster: one of its tabs, or a server by name.
      const node =
        c && !CLUSTER_TABS.includes(c)
          ? s.servers.find(
              (n) =>
                n.clusterId === cluster?.id && (n.name === c || n.id === c),
            )
          : undefined;
      if (cluster)
        out.push({ label: cluster.name, href: `/clusters/${cluster.name}` });
      if (node) out.push({ label: node.name, href: pathname });
      else if (c) out.push({ label: TAB_LABELS[c] ?? c, href: pathname });
    }
  } else if (projectByRef(s, a)) {
    // Projects / <project> / <service> / <tab>: /<project>/<service>/<tab>.
    const p = projectByRef(s, a)!;
    out.push({ label: "Projects", href: "/projects" });
    const app = b ? serviceByRef(s, a, b) : undefined;
    out.push({
      label: p.name,
      href: projectPath(p.id, "", s),
      // From a service page, another project opens on its overview.
      switcher: { kind: "project", id: p.id, tab: app ? "" : (b ?? "") },
    });
    if (app) {
      out.push({
        label: app.name,
        href: servicePath(app.id, "", s),
        switcher: { kind: "service", id: app.id, tab: c ?? "" },
      });
      if (c)
        out.push({
          label: TAB_LABELS[c] ?? c,
          href: d ? servicePath(app.id, c, s) : pathname,
        });
      // A deployment's details: Deployments / dpl_….
      if (c === "deployments" && d) out.push({ label: d, href: pathname });
    } else if (b) out.push({ label: TAB_LABELS[b] ?? b, href: pathname });
  } else {
    out.push({
      label: a === "settings" ? "Team" : (TAB_LABELS[a] ?? a[0].toUpperCase() + a.slice(1)),
      href: `/${a}`,
    });
    // Observability's logs are the gateway's request logs, not a service's.
    if (b)
      out.push({
        label: a === "observability" && b === "logs" ? "Logs" : (TAB_LABELS[b] ?? b),
        href: pathname,
      });
  }
  return out;
}

// ── Header menus ───────────────────────────────────────────────────────────

const ACTIVITY_TONE = {
  success: "success",
  failure: "danger",
  warning: "warning",
  info: "neutral",
} as const;

function Notifications() {
  const s = usePyo();
  // Muted topics (Settings → Notifications) stay in the activity log only.
  const all = activityIn(s).filter((e) => !isMuted(s, topicOf(e.type)));
  const events = all.slice(0, 8);
  const unread = all.filter(
    (e) =>
      e.at > s.notificationsReadAt &&
      (e.status === "failure" || e.status === "warning"),
  ).length;
  return (
    <Menu
      width="w-80"
      label="Notifications"
      hover
      trigger={(p) => (
        <button
          type="button"
          {...p}
          onClick={() => {
            p.onClick();
            if (unread) api.markNotificationsRead();
          }}
          // Hover opens the list too, so seeing it marks them read.
          onMouseEnter={() => {
            if (unread) api.markNotificationsRead();
          }}
          aria-label={
            unread ? `Notifications, ${unread} unread` : "Notifications"
          }
          className="relative inline-flex h-8 w-8 items-center justify-center rounded-full text-muted-foreground transition hover:bg-accent hover:text-foreground"
        >
          <BellIcon size={15} />
          {unread ? (
            <span className="absolute right-1.5 top-1.5 h-2 w-2 rounded-full border-2 border-sidebar bg-destructive" />
          ) : null}
        </button>
      )}
      items={[
        ...events.map((e) => ({
          label: (
            <span className="flex items-start gap-2 whitespace-normal py-0.5">
              <Dot tone={ACTIVITY_TONE[e.status]} className="mt-1.5" />
              <span className="min-w-0">
                <span className="block text-[12.5px] leading-5 text-foreground">
                  {e.title}
                </span>
                <span className="mt-0.5 block text-[11px] text-muted-foreground">
                  <LabelRow>
                    {e.actor.name}
                    <Badge>{timeAgo(e.at)}</Badge>
                  </LabelRow>
                </span>
              </span>
            </span>
          ),
          href:
            e.target.kind === "deployment"
              ? deploymentPath(e.target.id)
              : e.serviceId
                ? servicePath(e.serviceId, "", s)
                : e.clusterId
                  ? `/clusters/${clusterRef(s, e.clusterId)}`
                  : e.projectId
                    ? projectPath(e.projectId, "", s)
                    : "/activity",
        })),
        ...(events.length
          ? []
          : [{ type: "label" as const, label: "Nothing new in this team." }]),
        { type: "separator" as const },
        { label: "View all activity", href: "/activity" },
        { label: "Notification settings", href: "/notifications" },
      ]}
    />
  );
}

/**
 * The top bar's New button: what a team makes most. Anything else is made on
 * its own page (cron jobs, clusters, builders, members, a database import).
 * The two imports stay: nothing else leads to them.
 */
function NewMenu() {
  const s = usePyo();
  const navigate = useNavigate();
  const team = currentSlug();
  const clusters = s.clusters.filter((c) => c.teamId === s.currentTeamId);
  // Viewers can't create databases (the API needs developers and up).
  const me = s.members.find((m) => m.teamId === s.currentTeamId && m.email === s.user.email);
  const canCreateDatabase = !me || me.role !== "viewer";
  // Domains need developers and up too.
  const canAddDomain = canCreateDatabase;
  // Imports need admins and owners (the Import page's own check).
  const canImport = !!me && (me.role === "owner" || me.role === "admin");
  const sandboxes = sandboxServersIn(s).length > 0;
  const [dialog, setDialog] = useState<"domain" | null>(null);
  // A new database: the engine of the section you're in, else Postgres.
  const section = useTeamPathname().split("/")[1];
  const newDatabase = `/${isDbSection(section) ? section : "postgres"}/new`;
  return (
    <>
      <NewButton
        items={[
          {
            label: "Service",
            icon: <RocketLaunchIcon size={14} />,
            href: "/deploy/new",
          },
          ...(canCreateDatabase
            ? [
                {
                  label: "Database",
                  icon: <DatabaseIcon size={14} />,
                  href: newDatabase,
                },
              ]
            : []),
          ...(sandboxes && canCreateDatabase
            ? [
                {
                  label: "Sandbox",
                  icon: <CubeIcon size={14} />,
                  href: "/sandboxes/new",
                },
              ]
            : []),
          {
            label: "Project",
            icon: <ProjectIcon size={14} />,
            href: "/projects/new",
          },
          ...(canAddDomain
            ? [
                {
                  label: "Domain",
                  icon: <GlobeIcon size={14} />,
                  onSelect: () => setDialog("domain"),
                },
              ]
            : []),
          { type: "separator" },
          {
            label: "Server",
            icon: <HardDrivesIcon size={14} />,
            // Add server, on a connected cluster to start with (the page can
            // switch). No cluster yet: connect one first.
            onSelect: () => {
              const first =
                clusters.find(
                  (c) => c.status === "connected" || c.status === "degraded",
                ) ?? clusters[0];
              void (first
                ? navigate({
                    to: "/$team/clusters/$clusterId/servers/new",
                    params: { team, clusterId: first.name },
                  })
                : navigate({ to: "/$team/clusters/new", params: { team } }));
            },
          },
          { type: "separator" },
          {
            label: "From a Compose file",
            icon: <FileCodeIcon size={14} />,
            href: "/deploy/new?source=compose",
          },
          ...(canImport
            ? [
                {
                  label: "Import from a platform",
                  icon: <ArrowSquareInIcon size={14} />,
                  href: "/import/platform",
                },
              ]
            : []),
        ]}
      />
      <NewDomainDialog
        open={dialog === "domain"}
        onClose={() => setDialog(null)}
      />
    </>
  );
}

export function ProfileMenu() {
  const s = usePyo();
  const navigate = useNavigate();
  const { theme, setTheme } = useTheme();
  const updateAvailable = useUpdateAvailable();
  return (
    <Menu
      width="w-60"
      label="Account"
      hover
      trigger={(p) => (
        <button
          type="button"
          {...p}
          className="flex rounded-full transition hover:opacity-90"
        >
          <UserAvatar
            name={s.user.name}
            email={s.user.email}
            gravatar={s.user.gravatar}
            size={32}
          />
        </button>
      )}
      items={[
        {
          type: "label",
          label: (
            <span className="block truncate text-[12px] text-foreground">
              {s.user.email}
            </span>
          ),
        },
        { type: "separator" },
        {
          label: "Profile",
          icon: <UserCircleIcon size={14} />,
          href: "/profile",
        },
        // Installation settings (/settings), not the team's; teams have theirs in the sidebar.
        // Its admins only.
        ...(opensInstallationSettings(s.user)
          ? [
              {
                label: "Settings",
                icon: <GearSixIcon size={14} />,
                hint: updateAvailable ? (
                  <span className="text-[11px] text-info">Update available</span>
                ) : undefined,
                onSelect: () =>
                  void navigate({
                    to: updateAvailable ? "/updates" : "/settings",
                  }),
              },
            ]
          : []),
        {
          label: "API keys",
          icon: <KeyIcon size={14} />,
          onSelect: () => void navigate({ to: "/api-keys" }),
        },
        {
          label: "MCP",
          icon: <PlugsConnectedIcon size={14} />,
          onSelect: () => void navigate({ to: "/mcp" }),
        },
        { type: "separator" },
        { type: "label", label: "Theme" },
        {
          label: "Light",
          icon: <SunIcon size={14} />,
          hint: theme === "light" ? "✓" : undefined,
          onSelect: () => setTheme("light"),
        },
        {
          label: "Dark",
          icon: <MoonIcon size={14} />,
          hint: theme === "dark" ? "✓" : undefined,
          onSelect: () => setTheme("dark"),
        },
        {
          label: "System",
          icon: <DesktopIcon size={14} />,
          hint: theme === "system" ? "✓" : undefined,
          onSelect: () => setTheme("system"),
        },
        { type: "separator" },
        {
          label: "Sign out",
          icon: <SignOutIcon size={14} />,
          onSelect: () => {
            void auth
              .logout()
              .catch(() => undefined)
              .finally(() => {
                clearSessionHint();
                resetState();
                window.location.assign("/login");
              });
          },
        },
      ]}
    />
  );
}
