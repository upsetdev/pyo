import {
  createFileRoute,
  Link,
  Outlet,
  redirect,
  useRouterState,
} from "@tanstack/react-router";
import { useUpdateAvailable } from "~/components/pyo/UpdateSettings";
import { AppShell } from "~/components/shell/AppShell";
import { Page, PageHeader } from "~/components/ui/Panel";
import {
  opensInstallationSettings,
  type SETTINGS_PAGES,
} from "~/lib/pyo/paths";
import { getState } from "~/lib/pyo/store";
import { seo } from "~/lib/seo";

// Settings of this Pyo installation, for every team: backups of its own
// data, outgoing email, the GitHub App, analytics privacy, security (two-
// factor for everyone, the audit log's retention) and updates of Pyo
// itself, a page each. Pathless, so the pages sit at the root like /profile
// (/backups, /email) and /settings opens the first. The old
// /settings/<page> URLs redirect here.
// Team settings stay under each team (/:team/settings).
// Only the installation's admins open them, self-hosted and on a hosted Pyo.
// Anyone else is sent to their team, before anything renders (the
// snapshot, with the account, loads in /_app first).
export const Route = createFileRoute("/_app/_settings")({
  beforeLoad: () => {
    if (!opensInstallationSettings(getState().user))
      throw redirect({ to: "/", replace: true });
  },
  head: () => ({ meta: seo({ title: "Settings" }) }),
  component: InstallationSettings,
});

const TABS: { to: (typeof SETTINGS_PAGES)[number]; label: string }[] = [
  { to: "/backups", label: "Backups" },
  { to: "/email", label: "Email" },
  { to: "/github", label: "GitHub" },
  { to: "/observability", label: "Observability" },
  { to: "/security", label: "Security" },
  { to: "/updates", label: "Updates" },
];

function InstallationSettings() {
  const pathname = useRouterState({ select: (r) => r.location.pathname });
  const updateAvailable = useUpdateAvailable();
  return (
    <AppShell>
      <Page narrow>
        <div className="space-y-4">
          <PageHeader title="Settings" description="For this Pyo installation, across all teams." />
          {/* The page tabs' look (ui/Tabs, underline). These are links to
              root pages, which the team-relative tabs can't point at. */}
          <nav
            aria-label="Settings sections"
            className="scrollbar-none flex gap-4 overflow-x-auto border-b border-divider"
          >
            {TABS.map((t) => {
              const active = pathname === t.to;
              return (
                <Link
                  key={t.to}
                  to={t.to}
                  aria-current={active ? "page" : undefined}
                  className={`relative my-1 flex shrink-0 items-center gap-1.5 rounded px-2 py-2 text-[13px] font-medium transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-primary ${
                    active ? "text-foreground" : "text-muted-foreground hover:text-foreground"
                  }`}
                >
                  {t.label}
                  {t.to === "/updates" && updateAvailable ? (
                    <span className="h-1.5 w-1.5 rounded-full bg-info" aria-label="Update available" role="img" />
                  ) : null}
                  {active ? (
                    <span className="absolute inset-x-0 -bottom-[5px] h-0.5 rounded-full bg-primary" />
                  ) : null}
                </Link>
              );
            })}
          </nav>
        </div>
        <Outlet />
      </Page>
    </AppShell>
  );
}

/** A tab's body: its groups of settings, one under the other. */
export function SettingsSection({ children }: { children: React.ReactNode }) {
  return <div className="space-y-7">{children}</div>;
}
