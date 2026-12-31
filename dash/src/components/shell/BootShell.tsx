import {
  BellIcon,
  ListIcon,
  PlusIcon,
} from "@phosphor-icons/react";
import { SidebarIcon } from "./SidebarIcon";
import { Logo } from "~/components/site/Logo";
import { Button } from "~/components/ui/Button";
import { NAV_GROUPS, NAV_ICON_WEIGHT, NAV_LABEL, navIconClass, navItemClass } from "./nav";

// Marks the current page's link. It runs as soon as the links exist, before
// the first paint, because the app itself hasn't loaded yet. It rewrites the
// link's and icon's class before React hydrates, so those two elements
// suppress the expected hydration mismatch.
const markCurrent = `(function(){var p="/"+location.pathname.split("/").slice(2).join("/");p=p.replace(/\\/$/,"")||"/";document.querySelectorAll("[data-boot-href]").forEach(function(a){var h=a.dataset.bootHref,hs=[h].concat((a.dataset.match||"").split(",").filter(Boolean));if(a.hasAttribute("data-exact")?p===h:hs.some(function(x){return p===x||p.indexOf(x+"/")===0})){a.className=a.dataset.on;var i=a.querySelector("svg");if(i)i.setAttribute("class",a.dataset.iconOn)}})})()`;

/**
 * The dashboard's frame, in the static HTML: the real sidebar and top bar from
 * the first paint, before any JavaScript, in the same places as AppShell so
 * nothing moves when it takes over. Only what depends on data is a placeholder.
 */
export function BootShell() {
  const bar = BAR;
  return (
    <div className="boot-app h-full bg-sidebar">
      <aside className="boot-sidebar hidden lg:fixed lg:inset-y-0 lg:left-0 lg:flex lg:w-60 lg:flex-col">
        <div className="boot-menu-head flex h-14 shrink-0 items-center border-b border-transparent px-3">
          <span className="flex h-8 shrink-0 items-center px-[7px]">
            <Logo showName={false} />
          </span>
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
            <div className={`h-4 w-28 animate-pulse ${bar}`} />
          </div>
        </div>
        <div className="flex min-h-0 flex-1">
          <div className="boot-menu flex flex-1 flex-col overflow-hidden px-3 pb-4 pt-4">
            <div className="space-y-8">
              {NAV_GROUPS.map((g, i) => (
                <div key={i}>
                  {g.label ? <p className={`boot-menu-label ${NAV_LABEL}`}>{g.label}</p> : null}
                  <ul className="flex flex-col gap-1">
                    {g.items
                      .filter((item) => !item.feature)
                      .map((item) => {
                        const Icon = item.icon;
                        return (
                          <li key={item.href}>
                            <div
                              data-boot-href={item.href}
                              data-exact={item.exact ? "" : undefined}
                              data-match={item.match?.join(",")}
                              data-on={navItemClass(true)}
                              data-icon-on={navIconClass(true)}
                              className={navItemClass(false)}
                              suppressHydrationWarning
                            >
                              <Icon
                                size={16}
                                weight={NAV_ICON_WEIGHT}
                                className={navIconClass(false)}
                                suppressHydrationWarning
                              />
                              <span className="whitespace-nowrap">{item.label}</span>
                            </div>
                          </li>
                        );
                      })}
                  </ul>
                </div>
              ))}
            </div>
          </div>
          {/* A project's, service's, database's, cluster's or team settings' pages (section.tsx). */}
          <div className="boot-section min-w-0 flex-1 border-l border-shell-border px-3 pt-4">
            <div className="mb-2 flex h-[34px] items-center px-2.5">
              <div className={`h-3.5 w-20 animate-pulse ${bar}`} />
            </div>
            <div className="flex animate-pulse flex-col gap-1">
              {["w-16", "w-20", "w-14", "w-16"].map((w, i) => (
                <div key={i} className="flex h-[34px] items-center gap-3 px-2.5">
                  <div className={`h-4 w-4 ${bar}`} />
                  <div className={`h-3.5 ${w} ${bar}`} />
                </div>
              ))}
            </div>
          </div>
        </div>
      </aside>
      <script dangerouslySetInnerHTML={{ __html: markCurrent }} />
      <div className="boot-main flex h-full min-w-0 flex-col lg:pl-60">
        <div className="flex min-h-0 flex-1 flex-col bg-canvas">
          <div className="flex h-14 shrink-0 items-center gap-2 border-b border-border bg-canvas/85 px-4 md:px-8">
            <span className="-ml-1.5 inline-flex h-8 w-8 items-center justify-center rounded-full text-muted-foreground lg:hidden">
              <ListIcon size={16} />
            </span>
            <span className="-ml-1.5 hidden h-8 w-8 items-center justify-center rounded-full text-muted-foreground lg:inline-flex">
              <SidebarIcon />
            </span>
            <div className="min-w-0 flex-1" />
            <div className="flex shrink-0 items-center gap-3">
              <Button size="sm" tabIndex={-1}>
                <PlusIcon size={13} weight="bold" />
                <span className="hidden sm:inline">New</span>
              </Button>
              <span className="inline-flex h-8 w-8 items-center justify-center text-muted-foreground">
                <BellIcon size={16} />
              </span>
              <div className="h-8 w-8 animate-pulse rounded-full bg-muted" />
            </div>
          </div>
          <GroupedPageBoot />
          <ClusterSettingsBoot />
        </div>
      </div>
    </div>
  );
}

/** A text placeholder: a tint that shows on the page and on grey surfaces. */
const BAR = "rounded-md bg-foreground/[0.06]";
const SURFACE = "rounded-xl border border-frame-border bg-muted";

/**
 * Any other page, as GroupedPage draws it (wide): the title and subtitle,
 * a strip of four numbers, then a section of divided rows.
 */
function GroupedPageBoot() {
  return (
    <div className="boot-page-any mx-auto w-full max-w-[1120px] animate-pulse px-4 pb-16 pt-8 md:px-6 md:pt-12">
      <div className="mb-6 flex min-h-8 flex-col justify-center gap-1.5">
        <div className={`h-7 w-44 ${BAR}`} />
        <div className={`h-3.5 w-72 max-w-full ${BAR}`} />
      </div>
      <div className="space-y-7">
        <div className={`grid grid-cols-2 gap-px overflow-hidden bg-divider lg:grid-cols-4 ${SURFACE}`}>
          {[0, 1, 2, 3].map((i) => (
            <div key={i} className="space-y-2.5 bg-muted px-4 py-3.5">
              <div className={`h-3 w-16 ${BAR}`} />
              <div className={`h-5 w-12 ${BAR}`} />
            </div>
          ))}
        </div>
        <div className="space-y-2">
          <div className="flex min-h-6 items-center px-1">
            <div className={`h-3.5 w-24 ${BAR}`} />
          </div>
          <div className={`overflow-hidden [&>*+*]:border-t [&>*+*]:border-divider ${SURFACE}`}>
            {["w-40", "w-52", "w-32", "w-44", "w-36"].map((w, i) => (
              <div key={i} className="flex h-[52px] items-center gap-3 px-3.5">
                <div className={`h-8 w-8 shrink-0 rounded-lg ${BAR}`} />
                <div className={`h-3.5 ${w} ${BAR}`} />
                <div className={`ml-auto h-3.5 w-16 ${BAR}`} />
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}

/** A section's outline as Layered draws it: its label, then a flat surface. */
function BootCard({ title, body }: { title: string; body: string }) {
  return (
    <div className="space-y-2">
      <div className="flex min-h-6 items-center px-1">
        <div className={`h-3.5 ${title} ${BAR}`} />
      </div>
      <div className={`${body} ${SURFACE}`} />
    </div>
  );
}

/**
 * A cluster's Settings tab (clusters/$clusterId/settings.tsx), in its page's
 * place and columns: the header and tabs, then Metadata, Traffic, Traffic
 * routing, Gateway, mTLS and Danger zone beside Connection. Heights are
 * close to a typical cluster's.
 */
function ClusterSettingsBoot() {
  const bar = BAR;
  return (
    <div className="boot-page-cluster-settings mx-auto w-full max-w-[1120px] animate-pulse space-y-7 px-4 pb-16 pt-8 md:px-6 md:pt-12">
      <div className="space-y-4">
        <div className="flex flex-wrap items-start justify-between gap-x-6 gap-y-3">
          <div className="space-y-2">
            <div className={`h-7 w-56 ${bar}`} />
            <div className={`h-3.5 w-80 max-w-full ${bar} opacity-60`} />
          </div>
          <div className="flex gap-2">
            <div className="h-8 w-28 rounded-full border border-input bg-card" />
            <div className="h-8 w-44 rounded-full border border-input bg-card" />
          </div>
        </div>
        {/* Its tabs: from lg up the sidebar lists them. */}
        <div className="flex h-9 items-center gap-6 border-b border-border lg:hidden">
          {["w-16", "w-14", "w-20", "w-20", "w-14", "w-14"].map((w, i) => (
            <div key={i} className={`h-3.5 ${w} ${bar}`} />
          ))}
        </div>
      </div>
      <div className="grid gap-4 lg:grid-cols-[minmax(0,1.4fr)_minmax(0,1fr)]">
        <div className="space-y-4">
          <BootCard title="w-20" body="h-[160px]" />
          <BootCard title="w-14" body="h-[204px]" />
          <BootCard title="w-28" body="h-[244px]" />
          <BootCard title="w-16" body="h-[340px]" />
          <BootCard title="w-12" body="h-[104px]" />
          <BootCard title="w-24" body="h-[124px]" />
        </div>
        <BootCard title="w-20" body="h-[500px]" />
      </div>
    </div>
  );
}
