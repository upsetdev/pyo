import { teamPath, currentSlug } from "~/lib/pyo/paths";
import { Layered } from "~/components/ui/Layered";
import {
  ArrowLeftIcon,
  ArrowRightIcon,
  ArrowUpRightIcon,
  CircleNotchIcon,
  BracketsCurlyIcon,
  CaretRightIcon,
  CpuIcon,
  MapPinIcon,
  SlidersHorizontalIcon,
  DatabaseIcon,
  GlobeIcon,
  PackageIcon,
  PlugsIcon,
  SquaresFourIcon,
  RocketLaunchIcon,
} from "@phosphor-icons/react";
import { placesOf, locationLabel } from "~/lib/pyo/location";
import { Location } from "~/components/ui/Flag";
import { Link, useNavigate } from "@tanstack/react-router";
import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";
import { AppLink } from "~/components/ui/AppLink";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { FilterBar } from "~/components/ui/FilterBar";
import { Tabs } from "~/components/ui/Tabs";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { freeRoom, fitting, needsConfirm, roomWarning } from "~/lib/pyo/capacity";
import { Input, Select } from "~/components/ui/Field";
import { Page } from "~/components/ui/Panel";
import { ENGINE_LABEL } from "~/components/pyo/Databases";
import {
  companionDraft,
  draftFromTemplate,
  draftServerTags,
  emptyDraft,
  NEW_PROJECT,
  parseImageInput,
  suggestName,
  validateSection,
  type DeployDraft,
  type Issues,
  type Section,
  type SourceType,
  imageDefaults,
} from "~/lib/pyo/draft";
import { cpu, mem, timeAgo } from "~/lib/pyo/format";
import { STAGE_LABEL, stagePlan } from "~/lib/pyo/simulation";
import {
  deploymentPath,
  api,
  buildersIn,
  clustersIn,
  currentTeam,
  draftProject,
  newProjectFor,
  listedServices, usePyo,
} from "~/lib/pyo/store";
import { companionService, findTemplate, getTemplate } from "~/lib/pyo/templates";
import { toast } from "~/lib/pyo/toast";
import type { DeploymentStage, Template, TemplateDatabase } from "~/lib/pyo/types";
import {
  BrandMark,
  GIT_LOGO,
  GITHUB_LOGO,
  IconTile,
  TemplateLogo,
} from "../common";
import { TemplateGallery } from "../TemplateGallery";
import {
  DomainsStep,
  EnvStep,
  GeneralFields,
  NetworkingStep,
  ResourcesStep,
  TeamRepoList,
  SourceStep,
  TemplateFields,
  VolumesStep,
  sizeName,
} from "./steps";
import { Block, DeploySummary, LogoTile, useDraftSections, type Collapsible } from "./sections";
import { BLOCK, BLOCK_LIST } from "./style";
import {
  dbSummary,
  initialDbChoice,
  prepareDatabase,
  TemplateDatabaseFields,
  useDbProblems,
  useExtensionCatalog,
  type DbChoice,
} from "./TemplateDatabase";
import { fetchDatabaseExtensions, fetchImages } from "~/lib/pyo/backend";
import { useQuery } from "~/lib/pyo/query";
import { imageHost, imageLabel, registryIcon } from "~/components/pyo/ProjectCard";
import { providerOfService } from "~/lib/pyo/refs";
import { Logo } from "~/components/site/Logo";
import { ComposeImport } from "./ComposeImport";
import { InvalidLink, LinkedRepoNotes, useConnectedRepo } from "./DeployLink";
import { siGitlab } from "simple-icons";
import type { DeployLink } from "~/lib/pyo/deploy-link";

// New deploy in two screens. Start: a tab each for a repository (the team's
// own, or a pasted URL), an image and a template. Configure: one page where only name, project and cluster need a
// decision; everything else has defaults and sits in collapsed sections
// whose summary shows what will be used.

/** From the URL: ?template=mariadb, ?repo=https://github.com/o/r, ?image=nginx:1.27 (and ?project=). */
type Initial = {
  source?: SourceType | "compose";
  template?: string;
  project?: string;
  repo?: string;
  /** repo was picked from the team's own repositories on this host. */
  via?: "github" | "gitlab";
  image?: string;
};

export function DeployWizard({
  initial,
  link,
}: {
  initial: Initial;
  /** A "Deploy with Pyo" link, checked: it filled `initial` in when valid. */
  link?: DeployLink | null;
}) {
  const s = usePyo();
  const ws = currentTeam(s);
  const clusters = clustersIn(s);
  const defaultCluster =
    (ws?.defaultClusterId &&
      clusters.find(
        (c) => c.id === ws.defaultClusterId && c.status !== "unreachable",
      )?.id) ||
    clusters.find((c) => c.status === "connected")?.id ||
    "";
  const storageClassOf = (clusterId: string) =>
    clusters
      .find((c) => c.id === clusterId)
      ?.capabilities.storageClasses.find((x) => x.isDefault)?.name ?? "";

  // Coming from a project deploys into it; otherwise the service gets a project of its own.
  const base = (): DeployDraft =>
    emptyDraft(ws?.id ?? "", initial.project ?? NEW_PROJECT, defaultCluster);
  const withStorage = (d: DeployDraft): DeployDraft => ({
    ...d,
    volumes: d.volumes.map((v) => ({
      ...v,
      storageClass: v.storageClass || storageClassOf(d.clusterId),
    })),
  });
  const fromTemplate = (t: Template) =>
    withStorage(draftFromTemplate(t, base()));

  const preset = findTemplate(initial.template);
  // A link with ?repo= or ?image= opens straight on Configure, like pasting it.
  const imported = (patch?: Partial<DeployDraft>) => {
    if (!patch) return null;
    // A link's tree picks the branch and the folder to build.
    if (patch.git && link?.kind === "git")
      patch = {
        ...patch,
        git: { ...patch.git, branch: link.branch, buildContext: link.path || "." },
      };
    const d = { ...base(), ...patch };
    return { ...d, name: suggestName(d) };
  };
  const [draft] = useState<DeployDraft | null>(() =>
    preset
      ? fromTemplate(preset)
      : initial.repo
        ? imported(gitImport(initial.repo).patch)
        : initial.image
          ? imported(imageImport(initial.image, s.registries).patch)
          : null,
  );

  // The URL says what's being deployed, so the page can be linked and
  // reloaded: each choice goes into it, and the page (keyed on it) follows.
  const navigate = useNavigate({ from: "/$team/deploy/new" });
  const go = (p: Partial<Initial>) =>
    void navigate({
      search: (prev) => ({ project: prev.project, ...p }),
      replace: true,
    });

  if (!draft && initial.source === "compose")
    return <ComposeImport onBack={() => go({ source: undefined })} />;

  if (!draft)
    return (
      <StartScreen
        tab={initial.source === "image" || initial.source === "template" ? initial.source : "git"}
        onTab={(source) => go({ source })}
        recentIds={s.recentTemplateIds}
        notice={
          link?.kind === "invalid" ? (
            <InvalidLink title={link.title} message={link.message} />
          ) : link ? (
            <InvalidLink message="Pyo can't deploy what it points to." />
          ) : null
        }
        onTemplate={(t) => go({ template: t.id })}
        onImport={(patch) =>
          go(
            patch.sourceType === "git"
              ? { repo: gitParam(patch) }
              : { image: imageParam(patch) },
          )
        }
        onRepo={(repo, branch, via) =>
          go({ repo: `${repo}${branch ? `/tree/${branch}` : ""}`, via })
        }
        registries={s.registries}
      />
    );

  return (
    <Configure
      key={draft.sourceType + (draft.templateId ?? "")}
      initial={draft}
      link={link}
      connect={
        initial.via && draft.sourceType === "git"
          ? { kind: "git", provider: initial.via, repo: draft.git.repoUrl, branch: "", path: "" }
          : null
      }
      onBack={() =>
        // Back on the tab it came from.
        go({ source: draft.sourceType })
      }
    />
  );
}

/** ?repo= for a Git draft: the URL, with "/tree/<branch>" when it names one. */
export function gitParam(patch: Partial<DeployDraft>) {
  const g = patch.git;
  return g ? `${g.repoUrl}${g.branch ? `/tree/${g.branch}` : ""}` : "";
}

/**
 * A repository URL as pasted, made the HTTPS form builders clone:
 * "github.com/owner/repo", "git@github.com:owner/repo.git" and
 * "https://github.com/owner/repo.git" all become
 * "https://github.com/owner/repo".
 */
export function normalizeGitUrl(raw: string) {
  let url = raw.trim();
  const scp = /^[\w.-]+@([\w.-]+):(?!\/)(.+)$/.exec(url);
  if (scp) url = `https://${scp[1]}/${scp[2]}`;
  url = url.replace(/^(ssh|git):\/\/([^@/]+@)?([^/:]+)(:\d+)?\//, "https://$3/");
  if (!/^[a-z][a-z0-9+.-]*:\/\//i.test(url) && /^[\w-]+(\.[\w-]+)+(:\d+)?\//.test(url))
    url = `https://${url}`;
  return url.replace(/\/+$/, "").replace(/\.git$/, "");
}

/** ?image= for an image draft: "repo:tag" or "repo@sha256:…". */
export function imageParam(patch: Partial<DeployDraft>) {
  const i = patch.image;
  return i
    ? `${i.image}${i.reference.startsWith("sha256:") ? "@" : ":"}${i.reference}`
    : "";
}

/**
 * A Git URL as a draft: ".../tree/<branch>" picks that branch. Without
 * one, Pyo takes the repository's default branch when it's created.
 */
export function gitImport(raw: string): {
  patch?: Partial<DeployDraft>;
  error?: string;
} {
  const [, base = raw, branch = ""] =
    /^(.*?)(?:\/-)?\/tree\/([^?#]+)/.exec(raw.trim()) ?? [];
  const url = normalizeGitUrl(base);
  if (!/^https?:\/\/[^\s/]+\/\S+$/.test(url))
    return {
      error:
        "Enter the repository's HTTPS URL, e.g. https://github.com/owner/repo.",
    };
  const probe = emptyDraft("", "", "");
  // Port 8080 with a TCP check until the build reveals the EXPOSE'd port.
  // Pyo picks the check: a static site gets one of /.
  const defaults = imageDefaults("");
  return {
    patch: {
      sourceType: "git",
      git: {
        ...probe.git,
        repoUrl: url,
        branch: branch.replace(/\/+$/, ""),
        builder: "dockerfile",
      },
      ...defaults,
      healthCheck: { ...defaults.healthCheck, auto: "default" },
    },
  };
}

/** An image reference as a draft. */
export function imageImport(
  raw: string,
  registries: { id: string; host: string }[],
): { patch?: Partial<DeployDraft>; error?: string } {
  if (!raw.trim()) return { error: "Enter an image, e.g. nginx:1.27." };
  const probe = emptyDraft("", "", "");
  const parsed = parseImageInput(raw, registries);
  const issues = validateSection(
    "source",
    { ...probe, sourceType: "image", image: { ...probe.image, ...parsed } },
    { clusters: [], takenNames: [] },
  );
  if (issues.image || issues.reference)
    return { error: issues.image ?? issues.reference ?? "" };
  return {
    patch: {
      sourceType: "image",
      image: { ...probe.image, ...parsed, private: false },
      ...imageDefaults(parsed.image),
    },
  };
}

// ── Start ──────────────────────────────────────────────────────────────────

/** Hosts whose "host/owner/name" is a repository, not an image. */
const GIT_HOSTS = ["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/**
 * What a pasted value is. A repository has a scheme ("https://…"), the SSH
 * form ("git@host:owner/repo") or a Git host. Anything else is an image:
 * "nginx:1.27", "ghcr.io/owner/app:tag".
 */
export function importKind(raw: string, gitHosts: string[] = []): "git" | "image" {
  const v = raw.trim();
  if (/^(https?|ssh|git):\/\//i.test(v) || /^[\w.-]+@[\w.-]+:(?!\d+\/)/.test(v)) return "git";
  const host = /^([\w-]+(?:\.[\w-]+)+)(?::\d+)?\//.exec(v)?.[1]?.toLowerCase();
  return host && (GIT_HOSTS.includes(host) || gitHosts.includes(host)) ? "git" : "image";
}

/**
 * One field for a repository or an image: Pyo tells which it is from what
 * was pasted. Also the first step of onboarding.
 */
export function ImportPanel({
  title,
  hint,
  builderStep = false,
  initialKind,
  focusImport,
  onImport,
  registries,
}: {
  title?: ReactNode;
  /** In place of the note under the form. */
  hint?: ReactNode;
  /** A step of its own sets up the builder (onboarding), so no note about it here. */
  builderStep?: boolean;
  /** What the field expects before anything is typed, for its icon and its note. */
  initialKind: "git" | "image";
  focusImport: boolean;
  onImport: (patch: Partial<DeployDraft>) => void;
  registries: { id: string; host: string }[];
}) {
  const s = usePyo();
  const [value, setValue] = useState("");
  const [error, setError] = useState("");
  // The team's own GitLab hosts are repositories too.
  const gitHosts = s.gitConnections
    .filter((c) => c.teamId === s.currentTeamId)
    .map((c) => c.url.replace(/^https?:\/\//, "").replace(/\/.*$/, "").toLowerCase());
  const kind = value.trim() ? importKind(value, gitHosts) : initialKind;
  const hasBuilder =
    builderStep || buildersIn(s).some((b) => b.status === "ready");

  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (!value.trim()) {
      setError("Enter a repository URL or an image, e.g. nginx:1.27.");
      return;
    }
    const r = kind === "git" ? gitImport(value) : imageImport(value, registries);
    if (r.patch) onImport(r.patch);
    else setError(r.error ?? "");
  };

  return (
    <Layered
      bare
      title={title}
      footer={
        kind === "git" && !hasBuilder ? (
          <>
            No builder is ready yet.{" "}
            <Link
              to="/$team/builders"
              params={{ team: currentSlug() }}
              className="font-medium text-foreground hover:text-primary"
            >
              Add a builder
            </Link>{" "}
            to build from Git.
          </>
        ) : (
          (hint ??
            (!value.trim() ? (
              // Room for the note that comes with the first letter, so nothing under it moves.
              <span aria-hidden>{"\u00a0"}</span>
            ) : kind === "git"
                ? "A repository is built with its Dockerfile, or the framework detected."
                : "Private images use your registry logins from Integrations."))
        )
      }
    >
      <form onSubmit={submit} noValidate className="space-y-3">
        <div className="flex flex-col gap-2 sm:flex-row">
          <div className="relative flex-1">
            <span className="pointer-events-none absolute left-3.5 top-1/2 -translate-y-1/2 text-muted-foreground">
              {kind === "git" ? (
                <BrandMark icon={GIT_LOGO} size={15} tone="mono" />
              ) : (
                <PackageIcon size={15} aria-hidden />
              )}
            </span>
            <Input
              id="import-input"
              mono
              autoFocus={focusImport}
              value={value}
              onChange={(e) => {
                setValue(e.target.value);
                setError("");
              }}
              placeholder="Repository URL or image"
              aria-label="Repository URL or image"
              aria-invalid={error ? true : undefined}
              aria-describedby={error ? "import-error" : undefined}
              className="h-11 pl-10"
            />
          </div>
          <Button type="submit" size="lg">
            Continue <ArrowRightIcon size={14} />
          </Button>
        </div>
        {error ? (
          <p id="import-error" role="alert" className="text-[12.5px] text-destructive">
            {error}
          </p>
        ) : null}
      </form>
    </Layered>
  );
}

type StartTab = "git" | "image" | "template";

/**
 * Start: what to deploy, one kind at a time. Repository: the team's own, or a
 * pasted URL. Image: a reference. Template: the gallery.
 */
function StartScreen({
  notice,
  tab,
  onTab,
  recentIds,
  onTemplate,
  onImport,
  onRepo,
  registries,
}: {
  /** Above the tabs, e.g. what's wrong with a deploy link. */
  notice?: ReactNode;
  tab: StartTab;
  onTab: (t: StartTab) => void;
  recentIds: string[];
  onTemplate: (t: Template) => void;
  onImport: (patch: Partial<DeployDraft>) => void;
  /** One of the team's own repositories was picked. */
  onRepo: (repoUrl: string, branch: string, via: "github" | "gitlab") => void;
  registries: { id: string; host: string }[];
}) {
  return (
    <Page narrow>
      <h1 className="pt-2 text-[24px] font-semibold leading-tight tracking-tight">
        Deploy a service
      </h1>

      {notice}

      <Tabs<StartTab>
        label="What to deploy"
        size="md"
        pill
        value={tab}
        onChange={onTab}
        items={[
          { value: "git", label: <><BrandMark icon={GIT_LOGO} size={14} tone="mono" /> Repository</> },
          { value: "image", label: <><PackageIcon size={15} /> Image</> },
          { value: "template", label: <><SquaresFourIcon size={15} /> Template</> },
        ]}
      />

      {tab === "git" ? (
        <RepositoryTab onImport={onImport} onRepo={onRepo} />
      ) : tab === "image" ? (
        <ImageTab onImport={onImport} registries={registries} />
      ) : (
        <TemplateGallery
          previews={false}
          simple
          recentIds={recentIds}
          onSelect={onTemplate}
        />
      )}
    </Page>
  );
}

/** One field that searches the team's repositories and takes a pasted URL. */
function RepositoryTab({
  onImport,
  onRepo,
}: {
  onImport: (patch: Partial<DeployDraft>) => void;
  onRepo: (repoUrl: string, branch: string, via: "github" | "gitlab") => void;
}) {
  const s = usePyo();
  const [value, setValue] = useState("");
  const connected =
    s.githubInstallations.some((x) => x.teamId === s.currentTeamId) ||
    s.gitConnections.some((x) => x.teamId === s.currentTeamId);
  // The team's own GitLab hosts are repositories too.
  const gitHosts = s.gitConnections
    .filter((c) => c.teamId === s.currentTeamId)
    .map((c) => c.url.replace(/^https?:\/\//, "").replace(/\/.*$/, "").toLowerCase());
  // A pasted URL, not a search.
  const pasted =
    value.trim() && importKind(value, gitHosts) === "git" && /[/:]/.test(value.trim())
      ? gitImport(value).patch
      : undefined;
  const hasBuilder = buildersIn(s).some((b) => b.status === "ready");
  // A pasted repository on a connected host deploys through the connection
  // when it can see it.
  const host = pasted?.git?.repoUrl.replace(/^https?:\/\//, "").replace(/\/.*$/, "").toLowerCase();
  // Which host it's on, for its row's logo and name: GitHub, or GitLab (its own
  // site, the team's hosts, or a host named gitlab).
  const provider =
    host === "github.com"
      ? "github"
      : host && (host === "gitlab.com" || gitHosts.includes(host) || /(^|\.)gitlab\./.test(host))
        ? "gitlab"
        : undefined;
  const logo = provider === "github" ? GITHUB_LOGO : provider === "gitlab" ? siGitlab : GIT_LOGO;
  const via =
    provider === "github" && s.githubInstallations.some((x) => x.teamId === s.currentTeamId)
      ? "github"
      : provider === "gitlab" && host && gitHosts.includes(host)
        ? "gitlab"
        : undefined;
  return (
    <form
      noValidate
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (!pasted?.git) return;
        if (via) onRepo(pasted.git.repoUrl, pasted.git.branch, via);
        else onImport(pasted);
      }}
    >
      <TeamRepoList
        query={pasted ? "" : value}
        // The search every list has, as the top strip of the list's box.
        search={
          <FilterBar
            attached
            search={{
              value,
              onChange: setValue,
              label: connected ? "Search your repositories or paste a URL" : "Repository URL",
              placeholder: connected ? "Search your repositories or paste a URL" : "Paste a repository URL",
            }}
          />
        }
        onPick={(r) => onRepo(r.htmlUrl, r.defaultBranch || "", r.provider)}
        first={
          pasted?.git ? (
            <li>
              <button
                type="submit"
                className="flex w-full items-center gap-3 bg-primary/10 px-3 py-2.5 text-left text-[13px] transition-colors hover:bg-primary/15"
              >
                <BrandMark icon={logo} size={14} tone={provider ? "auto" : "mono"} />
                <span className="flex min-w-0 flex-1 items-center gap-2">
                  <span className="truncate font-medium">
                    {pasted.git.repoUrl.replace(/^https?:\/\//, "")}
                  </span>
                  {provider ? <Badge>{provider === "github" ? "GitHub" : "GitLab"}</Badge> : null}
                  {pasted.git.branch ? <Badge mono>{pasted.git.branch}</Badge> : null}
                </span>
                <span className="flex shrink-0 items-center gap-1 text-[12.5px] font-medium text-primary">
                  Continue <ArrowRightIcon size={13} />
                </span>
              </button>
            </li>
          ) : undefined
        }
      />
      {hasBuilder ? null : (
        <p className="px-1 text-[12.5px] text-muted-foreground">
          No builder is ready yet.{" "}
          <Link
            to="/$team/builders"
            params={{ team: currentSlug() }}
            className="font-medium text-foreground hover:text-primary"
          >
            Add a builder
          </Link>{" "}
          to build from Git.
        </p>
      )}
    </form>
  );
}

/**
 * One field that searches the images the team's services have run and takes
 * a typed one: "nginx:1.27", "ghcr.io/owner/app:tag". Listed are the ones
 * pulled from a registry; an image Pyo built belongs to its own service.
 */
function ImageTab({
  onImport,
  registries,
}: {
  onImport: (patch: Partial<DeployDraft>) => void;
  registries: { id: string; host: string }[];
}) {
  const s = usePyo();
  const [value, setValue] = useState("");
  const images = useQuery(`images:${s.currentTeamId}`, () => fetchImages(s.currentTeamId));
  const v = value.trim();
  // What's typed, as something to deploy. A repository pasted here works too.
  const gitHosts = s.gitConnections
    .filter((c) => c.teamId === s.currentTeamId)
    .map((c) => c.url.replace(/^https?:\/\//, "").replace(/\/.*$/, "").toLowerCase());
  const typed = !v
    ? null
    : importKind(v, gitHosts) === "git"
      ? gitImport(v)
      : imageImport(v, registries);
  // The name alone narrows the list: "nginx:1.27" still finds nginx.
  const q = v.toLowerCase().replace(/[:@][^/]*$/, "");
  const rows = (images.status === "success" ? images.data.images : [])
    .filter((i) => !i.built && !i.pushed && i.versions.length)
    .map((i) => ({
      i,
      latest: i.versions.reduce((a, b) => (b.lastDeployed > a.lastDeployed ? b : a)),
    }))
    .filter((r) => !q || r.i.repository.toLowerCase().includes(q))
    .sort((a, b) => b.latest.lastDeployed - a.latest.lastDeployed);
  const mark = (image: string) => {
    const icon = registryIcon(imageHost(image));
    return icon ? (
      <BrandMark icon={icon} size={14} />
    ) : (
      <PackageIcon size={14} className="shrink-0 text-muted-foreground" aria-hidden />
    );
  };
  const row = "flex w-full items-center gap-3 px-3 py-2.5 text-left text-[13px] transition-colors";
  return (
    <form
      noValidate
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (typed?.patch) onImport(typed.patch);
      }}
    >
      <div className="overflow-hidden rounded-xl border border-frame-border bg-foreground/[0.04]">
        <FilterBar
          attached
          search={{
            value,
            onChange: setValue,
            label: "Search your images or type one",
            placeholder: "Search your images or type one, e.g. nginx:1.27",
          }}
        />
        <ul aria-label="Your images" className="h-[344px] list-rows overflow-y-auto">
          {typed?.patch ? (
            <li>
              <button type="submit" className={`${row} bg-primary/10 hover:bg-primary/15`}>
                {typed.patch.image ? (
                  mark(typed.patch.image.image)
                ) : (
                  <BrandMark icon={GIT_LOGO} size={14} tone="mono" />
                )}
                <span className="flex min-w-0 flex-1 items-center gap-2">
                  <span className="truncate font-medium">
                    {typed.patch.image
                      ? imageLabel(typed.patch.image.image)
                      : typed.patch.git?.repoUrl.replace(/^https?:\/\//, "")}
                  </span>
                  {typed.patch.image ? (
                    <Badge mono>{typed.patch.image.reference.replace(/^sha256:(.{12}).*$/, "$1")}</Badge>
                  ) : null}
                </span>
                <span className="flex shrink-0 items-center gap-1 text-[12.5px] font-medium text-primary">
                  Continue <ArrowRightIcon size={13} />
                </span>
              </button>
            </li>
          ) : null}
          {images.status === "loading" ? (
            <li className="flex items-center gap-2 px-3 py-4 text-[12.5px] text-muted-foreground">
              <CircleNotchIcon size={13} className="animate-spin" /> Loading images…
            </li>
          ) : rows.length ? (
            rows.slice(0, 100).map(({ i, latest }) => (
              <li key={i.repository}>
                <button
                  type="button"
                  onClick={() => {
                    const r = imageImport(latest.image, registries);
                    if (r.patch) onImport(r.patch);
                  }}
                  className={`${row} hover:bg-accent/40`}
                >
                  {mark(i.repository)}
                  <span className="flex min-w-0 flex-1 items-center gap-2">
                    <span className="truncate font-medium">{imageLabel(i.repository)}</span>
                    <Badge mono>{latest.label}</Badge>
                  </span>
                  <span className="hidden shrink-0 text-[12px] text-muted-foreground sm:block">
                    {timeAgo(latest.lastDeployed)}
                  </span>
                </button>
              </li>
            ))
          ) : typed?.patch ? null : (
            <li
              role={typed?.error ? "alert" : undefined}
              className={`px-3 py-4 text-[12.5px] ${typed?.error ? "text-destructive" : "text-muted-foreground"}`}
            >
              {typed?.error
                ? typed.error
                : images.status === "error"
                  ? images.error
                  : "No images deployed yet. Type one to deploy it."}
            </li>
          )}
        </ul>
        {/* As the repository list ends: where to go for one that isn't here. */}
        <div className="flex flex-wrap items-center justify-end gap-x-3 gap-y-1 border-t border-divider px-3 py-2 text-[12px]">
          <span className="text-muted-foreground">Private image?</span>
          <AppLink
            href="/integrations#registries"
            target="_blank"
            rel="noreferrer"
            className="inline-flex items-center gap-1 whitespace-nowrap font-medium text-primary hover:text-primary/80"
          >
            Add a registry login
            <ArrowUpRightIcon size={12} />
          </AppLink>
        </div>
      </div>
    </form>
  );
}

// ── Configure ──────────────────────────────────────────────────────────────

/**
 * The Postgres database a repository or an image can ask for. With no names
 * of its own, the API gives the service the database's: DATABASE_URL and
 * DATABASE_URL_DIRECT.
 */
const OWN_DATABASE: TemplateDatabase = { engine: "postgres", env: {} };

function Configure({
  initial,
  link,
  connect,
  onBack,
}: {
  initial: DeployDraft;
  /** The "Deploy with Pyo" link it came from. */
  link?: DeployLink | null;
  /** A repository picked from the team's own: found again through its connection. */
  connect?: DeployLink | null;
  onBack: () => void;
}) {
  const s = usePyo();
  const navigate = useNavigate();
  const [d, setDraft] = useState(initial);
  const [attempted, setAttempted] = useState(false);
  const formRef = useRef<HTMLDivElement>(null);
  const set = (patch: Partial<DeployDraft>) =>
    setDraft((cur) => ({ ...cur, ...patch }));
  // A linked repository the team's connection sees: deploy through it.
  // Not once the repository was changed by hand.
  useConnectedRepo(link ?? connect, (git, repoUrl) =>
    setDraft((cur) =>
      cur.git.repoUrl !== repoUrl || cur.git.installationId || cur.git.gitConnectionId
        ? cur
        : { ...cur, git: { ...cur.git, ...git, branch: cur.git.branch || git.branch || "" } },
    ),
  );

  // The project's services, so the Environment section can flag a
  // ${{service.VAR}} reference that can't be filled in.
  const providers = useMemo(
    () => listedServices(s).filter((a) => a.projectId === d.projectId).map((a) => providerOfService(a)),
    [s.services, d.projectId],
  );
  // Services this form made: shown in the store at once, they don't count
  // as taking the draft's own name or domains.
  const [ownIds, setOwnIds] = useState<string[]>([]);
  const [creating, setCreating] = useState(false);
  // While it's being created the form was valid: no problems flash up.
  const showProblems = attempted && !creating;
  const sections = useDraftSections(d, set, showProblems, [], providers, ownIds);
  const { t, all, count, shown, header, summaries, rows, icons, runsOn } = sections;

  // A template's databases: each picked or made, connected on create. A
  // repository or an image can ask for one Postgres database of its own.
  const [ownDb, setOwnDb] = useState(false);
  const reqs = t ? t.databases : ownDb ? [OWN_DATABASE] : [];
  const [dbs, setDbs] = useState<DbChoice[]>(() =>
    (getTemplate(initial.templateId)?.databases ?? []).map(initialDbChoice),
  );
  const toggleOwnDb = () => {
    setDbs(ownDb ? [] : [initialDbChoice(OWN_DATABASE)]);
    setDbError("");
    setOwnDb(!ownDb);
  };
  const catalog = useExtensionCatalog();
  const dbProblems = useDbProblems(reqs, dbs, d.clusterId, d.name, catalog);
  const [dbError, setDbError] = useState("");
  const made = useRef<{ projectId?: string; companions: string[] }>({ companions: [] });
  const clusterName = s.clusters.find((c) => c.id === d.clusterId)?.name ?? "the cluster";

  // A very large replica count asks first (the API holds it back otherwise).
  const free = freeRoom(s.servers, d.clusterId, {
    servers: d.placement === "servers" ? d.serverNames : [],
    tags: d.placement === "tags" ? draftServerTags(s, d) : [],
    gpu: d.resources.gpu,
  });
  const big =
    needsConfirm(d.replicas, 0, free ? fitting(d.resources, 0, free) : null)
      ? (roomWarning("run", d.replicas, d.resources, 0, free) ?? "")
      : null;
  const [asking, setAsking] = useState(false);

  const deploy = async (confirm = false) => {
    setAttempted(true);
    if (count || dbProblems.some(Boolean)) {
      // Bring the first problem into view.
      requestAnimationFrame(() =>
        formRef.current
          ?.querySelector<HTMLElement>("[aria-invalid=true], [data-error=true]")
          ?.scrollIntoView({ behavior: "smooth", block: "center" }),
      );
      return;
    }
    if (big !== null && !confirm) {
      setAsking(true);
      return;
    }
    const databases: { id: string; env: Record<string, string> }[] = [];
    if (reqs.length) {
      setCreating(true);
      setDbError("");
      const next = [...dbs];
      // Which of the extensions it needs Pyo turns on: from the catalog.
      let known = catalog;
      if (!known && reqs.some((r) => r.extensions?.length))
        known = await fetchDatabaseExtensions().then((r) => r.extensions, () => null);
      if (!known && reqs.some((r) => r.extensions?.length)) {
        setCreating(false);
        setDbError("Couldn't load the database extensions. Try again.");
        return;
      }
      for (const [i, req] of reqs.entries()) {
        const existing = s.databases.find((x) => x.id === next[i].existingId);
        const r = await prepareDatabase(req, next[i], d.clusterId, d.name, existing, known ?? []);
        if ("error" in r) {
          setCreating(false);
          setDbs(next);
          setDbError(r.error);
          requestAnimationFrame(() => document.getElementById(`deploy-database-${i}`)?.scrollIntoView({ behavior: "smooth", block: "center" }));
          return;
        }
        // Made now: picked from here on, so a retry doesn't make another.
        if (next[i].mode === "new") next[i] = { ...next[i], mode: "existing", existingId: r.id };
        databases.push({ id: r.id, env: req.env });
      }
      setDbs(next);
      setCreating(false);
    }
    // Services that come with it (Plausible's ClickHouse), first: its
    // variables point at them.
    // What a refused try already made is kept for the next one.
    let target = made.current.projectId ? { ...d, projectId: made.current.projectId } : d;
    if (t?.companions.length) {
      setCreating(true);
      // One new project for them all, made first.
      if (target.projectId === NEW_PROJECT) {
        const p = api.startProject(newProjectFor(s, d.name, d.teamId));
        if (!(await p.done)) {
          setCreating(false);
          setDbError("Couldn't create the project.");
          return;
        }
        made.current.projectId = p.id;
        target = { ...d, projectId: p.id };
      }
      for (const c of t.companions) {
        const name = companionService(t, c, d.name);
        if (made.current.companions.includes(name)) continue;
        const registryId = parseImageInput(c.image, s.registries).registryId;
        const { done } = api.createService(companionDraft(t, c, target, registryId));
        if (!(await done)) {
          setCreating(false);
          setDbError(`Couldn't create ${name}.`);
          return;
        }
        made.current.companions.push(name);
      }
    }
    // On to the deployment once the API has the service. A refusal shows
    // as a toast and the form stays as it is.
    setCreating(true);
    const { serviceId, deploymentId, done } = api.createService(target, { databases, confirm });
    setOwnIds((ids) => [...ids, serviceId]);
    if (!(await done)) {
      setCreating(false);
      return;
    }
    toast({ tone: "info", title: `Deploying ${d.name}` });
    void navigate({ href: teamPath(currentSlug(), deploymentPath(deploymentId)) });
  };

  const plan = stagePlan(
    d.sourceType === "git"
      ? { ...d.git, type: "git", builder: "dockerfile", webhook: "inactive" }
      : { type: "image", ...d.image },
    "manual",
  );

  // Rows open on a click; one with a problem (after Deploy) opens by itself,
  // and so does Volumes for a template that keeps data.
  const [open, setOpen] = useState<Partial<Record<Collapsible, boolean>>>({});
  const bad = (k: Collapsible) => showProblems && !!Object.keys(all[k]).length;
  const isOpen = (k: Collapsible) =>
    bad(k) || (open[k] ?? ((k === "volumes" && !!t?.storage?.required) || (k === "domains" && "domains" in all.domains)));
  const toggle = (k: Collapsible) =>
    setOpen((o) => ({ ...o, [k]: !isOpen(k) }));
  // Where it runs starts closed, on the default: its row says where. It
  // opens on a click, or by itself when something there needs attention.
  const [placing, setPlacing] = useState(false);
  const badPlace = showProblems && ["clusterId", "placement"].some((k) => k in all.general);
  // What most deploys set shows from the start: variables and domains, and
  // the volumes of a template that keeps data. The rest has working
  // defaults and waits under Advanced options, which opens by itself when
  // something in there needs attention or there's no place to run yet.
  const upFront = (k: Collapsible) =>
    k === "env" || k === "domains" || (k === "volumes" && !!t?.storage?.required);
  const mainRows = rows.filter((r) => upFront(r.k));
  const moreRows = rows.filter((r) => !upFront(r.k));
  const [more, setMore] = useState(false);
  const showMore = more || badPlace || !runsOn || moreRows.some((r) => bad(r.k));
  const row = ({ k, title, body }: (typeof rows)[number]) => (
    <Block
      key={k}
      id={k}
      icon={icons[k]}
      title={title}
      description={bad(k) ? "Needs attention" : summaries[k]}
      open={isOpen(k)}
      error={bad(k)}
      onToggle={() => toggle(k)}
    >
      {body}
    </Block>
  );
  return (
    <Page narrow>
      <div>
        <Button variant="ghost" size="sm" onClick={onBack} className="-ml-3">
          <ArrowLeftIcon size={13} /> Back
        </Button>
        {/* What's being deployed: its logo, its name, and where it comes from. */}
        <div className="mt-4 flex items-start gap-3.5">
          <span className="mt-1 flex shrink-0">{header.icon}</span>
          <div className="min-w-0 flex-1">
            {/* A long name takes a second line before it's cut. */}
            <h1 className="line-clamp-2 text-[24px] font-semibold leading-tight tracking-tight [overflow-wrap:anywhere]">
              Deploy {header.title}
            </h1>
            <div className="mt-1 truncate text-[13px] text-muted-foreground">
              {header.sub}
            </div>
          </div>
        </div>
      </div>

      {link?.kind === "git" && d.sourceType === "git" ? (
        <LinkedRepoNotes provider={link.provider} />
      ) : null}

      <div ref={formRef} className="space-y-2">
        {/* The project and the name: the first thing to fill in, so its fields show without a header. */}
        <section
          id="deploy-general"
          aria-label="Project and name"
          data-error={(showProblems && ["name", "projectId"].some((k) => k in all.general)) || undefined}
          className={`${BLOCK} scroll-mt-20 px-3.5 py-3.5`}
        >
          <GeneralFields d={d} set={set} errors={shown("general")} part="name" />
        </section>
        {t && t.fields.length ? (
          <Block
            id="template"
            icon={<SlidersHorizontalIcon size={15} />}
            title={`${t.name} settings`}
            description={t.fields.map((f) => f.label).slice(0, 3).join(", ")}
            error={showProblems && Object.keys(all.general).some((k) => k.startsWith("field."))}
          >
            <div className="space-y-4">
              <TemplateFields d={d} set={set} errors={shown("general")} />
              {t.hints.length ? (
                <ul className="space-y-1 border-t border-divider pt-3 text-[12.5px] text-muted-foreground">
                  {t.hints.map((h) => (
                    <li key={h}>{h}</li>
                  ))}
                </ul>
              ) : null}
            </div>
          </Block>
        ) : null}

        {t
          ? reqs.map((req, i) =>
              dbs[i] ? (
                <Block
                  key={req.engine}
                  id={`database-${i}`}
                  icon={<DatabaseIcon size={15} />}
                  title={reqs.length > 1 ? `${ENGINE_LABEL[req.engine]} database` : "Database"}
                  description={dbSummary(req, dbs[i], d.name, s.databases.find((x) => x.id === dbs[i].existingId))}
                  error={(showProblems && !!dbProblems[i]) || !!dbError}
                >
                  <div className="space-y-3">
                    <TemplateDatabaseFields
                      req={req}
                      clusterId={d.clusterId}
                      clusterName={clusterName}
                      service={d.name}
                      value={dbs[i]}
                      onChange={(v) => {
                        setDbs((cur) => cur.map((x, j) => (j === i ? v : x)));
                        setDbError("");
                      }}
                      problem={showProblems ? dbProblems[i] : ""}
                      catalog={catalog}
                    />
                    {dbError ? (
                      <p className="text-[12.5px] text-destructive" role="alert">
                        {dbError}
                      </p>
                    ) : null}
                  </div>
                </Block>
              ) : null,
            )
          : null}

        {/* A database of its own, for a repository or an image: added and
            removed from the header. */}
        {t ? null : (
          <Block
            id="database-0"
            icon={<DatabaseIcon size={15} />}
            title="Database"
            description={
              ownDb && dbs[0]
                ? dbSummary(OWN_DATABASE, dbs[0], d.name, s.databases.find((x) => x.id === dbs[0].existingId))
                : "None"
            }
            error={ownDb && ((showProblems && !!dbProblems[0]) || !!dbError)}
            open={ownDb}
            action={
              <Button size="xs" variant={ownDb ? "ghost" : "secondary"} onClick={toggleOwnDb}>
                {ownDb ? "Remove" : "Add Postgres"}
              </Button>
            }
          >
            {ownDb && dbs[0] ? (
              <div className="space-y-3">
                <TemplateDatabaseFields
                  req={OWN_DATABASE}
                  clusterId={d.clusterId}
                  clusterName={clusterName}
                  service={d.name}
                  value={dbs[0]}
                  onChange={(v) => {
                    setDbs([v]);
                    setDbError("");
                  }}
                  problem={showProblems ? dbProblems[0] : ""}
                  catalog={catalog}
                />
                <p className="text-[12px] text-muted-foreground">
                  The service gets its address as DATABASE_URL.
                </p>
                {dbError ? (
                  <p className="text-[12.5px] text-destructive" role="alert">
                    {dbError}
                  </p>
                ) : null}
              </div>
            ) : null}
          </Block>
        )}

        {/* What most deploys set, as one list of closed rows. */}
        <div className={BLOCK_LIST}>{mainRows.map(row)}</div>

        {/* Everything else has a working default. */}
        <button
          type="button"
          aria-expanded={showMore}
          aria-controls="deploy-advanced"
          onClick={() => setMore(!showMore)}
          className="flex items-center gap-1.5 px-1 py-1.5 text-[12.5px] font-medium text-muted-foreground transition-colors hover:text-foreground"
        >
          <CaretRightIcon size={12} className={`transition-transform ${showMore ? "rotate-90" : ""}`} />
          Advanced options
        </button>
        {showMore ? (
          <div id="deploy-advanced" className={BLOCK_LIST}>
            <Block
              id="placement"
              icon={<MapPinIcon size={15} />}
              title="Where it runs"
              description={runsOn ? `Runs ${runsOn.startsWith("anywhere") ? runsOn : `on ${runsOn}`}` : "Pick where it runs"}
              error={badPlace}
              open={placing || badPlace || !runsOn}
              onToggle={() => setPlacing((v) => !v)}
            >
              <GeneralFields d={d} set={set} errors={shown("general")} part="placement" />
            </Block>
            {moreRows.map(row)}
          </div>
        ) : null}

        {/* No summary table: each row above already says what it is set to. */}
        <div className="space-y-2 pt-4">
              <>
              <ConfirmDialog
                open={asking}
                onClose={() => setAsking(false)}
                tone="primary"
                title={`Start ${d.replicas} replicas?`}
                description={big ?? ""}
                confirmLabel="Deploy"
                onConfirm={() => {
                  setAsking(false);
                  void deploy(true);
                }}
              />
              <Button size="lg" className="h-12 w-full text-[15px]" disabled={creating} onClick={() => void deploy()}>
                <RocketLaunchIcon size={17} weight="fill" /> {creating ? "Creating" : "Deploy"}
                {d.name && !creating ? ` ${d.name}` : ""}
              </Button>
              </>
            {showProblems && (count || dbProblems.some(Boolean)) ? (
                <p className="text-center text-[12.5px] text-destructive" role="alert">
                  {count ? (
                    <LabelRow className="justify-center">
                      {Object.values(all).flatMap((i) => Object.values(i))[0]}
                      {count > 1 ? <Badge tone="danger">+{count - 1} more</Badge> : null}
                    </LabelRow>
                  ) : (
                    dbProblems.find(Boolean)
                  )}
                </p>
              ) : (
                <p className="text-center text-[12px] text-muted-foreground">
                  You can change all of this later in the service&apos;s settings.
                </p>
              )}
        </div>
      </div>
    </Page>
  );
}
