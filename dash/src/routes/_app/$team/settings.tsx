import { createFileRoute, Outlet } from "@tanstack/react-router";
import { GroupedPage } from "~/components/ui/Grouped";
import { Page, PageHeader } from "~/components/ui/Panel";
import { SectionTabs } from "~/components/shell/section";
import { useTeamPathname } from "~/lib/pyo/paths";
import { seo } from "~/lib/seo";

export const Route = createFileRoute("/_app/$team/settings")({
  head: () => ({ meta: seo({ title: "Team" }) }),
  component: SettingsLayout,
});

// The team's settings, a page each, listed by the sidebar (section.tsx). The
// page is titled with the one you're in.
const TITLES: Record<string, string> = {
  "/settings": "Settings",
  "/settings/billing": "Billing",
  "/settings/observability": "Observability",
};

function SettingsLayout() {
  const pathname = useTeamPathname();
  const tabs = <SectionTabs pill />;
  // General and Observability: the grouped column (Grouped.tsx). Billing
  // keeps the panels until it's redone the same way.
  if (pathname === "/settings" || pathname === "/settings/observability")
    return (
      <GroupedPage title={TITLES[pathname] ?? "Settings"} actions={tabs}>
        <Outlet />
      </GroupedPage>
    );
  return (
    <Page>
      <div className="space-y-4">
        <PageHeader title={TITLES[pathname] ?? "Settings"} />
        {tabs}
      </div>
      <Outlet />
    </Page>
  );
}
