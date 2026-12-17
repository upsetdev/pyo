import {
  ArrowSquareOutIcon,
  BuildingsIcon,
  InfoIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useEffect, useState } from "react";
import { BrandMark, GITHUB_LOGO } from "~/components/pyo/common";
import { useHosted } from "~/components/pyo/Managed";
import { Badge, LabelRow } from "~/components/ui/Badge";
import { Button, buttonClass } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input } from "~/components/ui/Field";
import { Footnotes, Group, Row, Section } from "~/components/ui/Grouped";
import { StatusNote } from "~/components/ui/StatusNote";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { GithubInstallation } from "~/lib/pyo/types";

/** GitHub's round mark, for the section heading. */
const MARK = <BrandMark icon={GITHUB_LOGO} size={14} />;

// This installation's GitHub App, on Settings (/github). The installation
// admin creates it once with GitHub's manifest flow. GitHub sends them back
// to /github?github=created. Teams then connect their own accounts in the
// GitHub card on Integrations.

/** Create the app, or see and remove it. */
export function GithubSettingsSection() {
  const s = usePyo();
  // GitHub sends the admin back with ?github=created (or an error).
  useEffect(() => {
    const q = new URLSearchParams(window.location.search).get("github");
    if (!q) return;
    if (q === "created")
      toast({
        title: "GitHub App created",
        description: "Teams connect GitHub in Integrations.",
      });
    else
      toast({
        tone: "error",
        title:
          q === "expired"
            ? "That took too long. Try again."
            : "GitHub didn't create the app. Try again.",
      });
    window.history.replaceState(null, "", window.location.pathname);
  }, []);
  if (!s.user.isAdmin)
    return (
      <Section label="GitHub App" iconNode={MARK}>
        <Footnotes
          items={[
            {
              icon: LockSimpleIcon,
              text: "Only the installation's admin manages the GitHub App.",
            },
          ]}
        />
      </Section>
    );
  return s.github ? <GithubApp /> : <GithubAppSetup />;
}

/** A button-styled link to a page on GitHub. */
function GithubLink({ href, children }: { href: string; children: string }) {
  return (
    <a
      href={href}
      target="_blank"
      rel="noreferrer"
      className={buttonClass("secondary", "sm")}
    >
      {children} <ArrowSquareOutIcon size={12} aria-hidden />
    </a>
  );
}

/**
 * GitHub wants new permissions (pull requests, checks, deployments). The
 * app's owner adds them to the app first, then each account approves them
 * once. Nothing when all are there.
 */
export function GithubPermissionsNote({
  installs,
}: {
  installs: GithubInstallation[];
}) {
  const s = usePyo();
  const app = s.github;
  if (!app) return null;
  const icon = <WarningIcon size={14} weight="bold" />;
  if (app.missingPermissions?.length)
    return (
      <StatusNote
        tone="warning"
        icon={icon}
        title="GitHub needs new permissions"
        action={
          s.user.isAdmin && app.permissionsUrl ? (
            <GithubLink href={app.permissionsUrl}>Update app</GithubLink>
          ) : undefined
        }
      >
        {s.user.isAdmin
          ? "Add them to the GitHub App, then approve them once."
          : "An admin adds them to the GitHub App first."}
      </StatusNote>
    );
  const pending = installs.filter(
    (g) => g.missingPermissions?.length && g.approveUrl,
  );
  if (!pending.length) return null;
  return (
    <StatusNote
      tone="warning"
      icon={icon}
      title="GitHub needs new permissions approved once"
      action={
        pending.length === 1 ? (
          <GithubLink href={pending[0].approveUrl!}>Approve</GithubLink>
        ) : undefined
      }
    >
      {pending.length === 1 ? (
        `For ${pending[0].account}. Previews wait until then.`
      ) : (
        <>
          For{" "}
          {pending.map((g, i) => (
            <span key={g.id}>
              {i ? (i === pending.length - 1 ? " and " : ", ") : ""}
              <a
                href={g.approveUrl}
                target="_blank"
                rel="noreferrer"
                className="font-medium text-primary hover:text-primary/80"
              >
                {g.account}
              </a>
            </span>
          ))}
          . Previews wait until then.
        </>
      )}
    </StatusNote>
  );
}

/** The installation's GitHub App, for its admin: where it is, and removing it. */
function GithubApp() {
  const s = usePyo();
  const [removing, setRemoving] = useState(false);
  const app = s.github;
  if (!app) return null;
  return (
    <Section label="GitHub App" iconNode={MARK}>
      <Group>
        <Row
          iconNode={<BrandMark icon={GITHUB_LOGO} size={15} />}
          title={
            <a
              href={app.htmlUrl}
              target="_blank"
              rel="noreferrer"
              className="hover:text-primary"
            >
              <LabelRow>
                GitHub App<Badge mono>{app.slug}</Badge>
              </LabelRow>
            </a>
          }
          subtitle={
            <LabelRow>
              For every team
              <Badge>owned by {app.owner}</Badge>
              <Badge>
                {app.webhookActive
                  ? "pushes by webhook"
                  : "pushes checked every minute"}
              </Badge>
            </LabelRow>
          }
          right={
            <Button
              variant="ghost"
              size="xs"
              className="text-destructive"
              onClick={() => setRemoving(true)}
            >
              Remove
            </Button>
          }
        />
        {app.missingPermissions?.length ? (
          <Row
            iconNode={
              <WarningIcon size={15} weight="bold" className="text-warning" />
            }
            title="The app needs new permissions"
            subtitle="Each account then approves them once."
            right={
              app.permissionsUrl ? (
                <GithubLink href={app.permissionsUrl}>Update app</GithubLink>
              ) : undefined
            }
          >
            <LabelRow>
              {app.missingPermissions.map((p) => (
                <Badge key={p} mono>
                  {p}
                </Badge>
              ))}
            </LabelRow>
          </Row>
        ) : null}
        {app.signIn === false ? (
          <Row
            iconNode={
              <WarningIcon size={15} weight="bold" className="text-warning" />
            }
            title="Signing in with GitHub is off"
            subtitle="Add the account permission Email addresses: Read-only."
            right={
              app.permissionsUrl ? (
                <GithubLink href={app.permissionsUrl}>Update app</GithubLink>
              ) : undefined
            }
          />
        ) : null}
      </Group>
      <Footnotes
        items={[
          {
            icon: InfoIcon,
            text: "Each team connects its own accounts in Integrations.",
          },
          ...(app.signIn === false
            ? []
            : [
                {
                  icon: InfoIcon,
                  text: "People can also sign in to Pyo with GitHub through this app.",
                },
              ]),
        ]}
      />
      <ConfirmDialog
        open={removing}
        onClose={() => setRemoving(false)}
        title="Remove the GitHub App?"
        description="Removes the GitHub App from Pyo. Every team loses private repos and deploy on push."
        confirmLabel="Remove"
        onConfirm={async () => {
          if (await api.removeGithubApp()) toast({ title: "GitHub App removed" });
        }}
      />
    </Section>
  );
}

/** GitHub can only deliver webhooks to a public https address. */
const publicHttps = (url: string) => {
  const m = /^https:\/\/([^/:]+)/.exec(url.trim());
  return (
    !!m &&
    !/^(localhost|127\.|10\.|192\.168\.|100\.)|\.local(host)?$/.test(m[1])
  );
};

/**
 * Create the GitHub App: the dashboard's address, and an organization. A
 * hosted Pyo has one public address, which the API uses, so it isn't asked.
 */
function GithubAppSetup() {
  const s = usePyo();
  const hosted = useHosted();
  const [publicUrl, setPublicUrl] = useState(
    s.email?.publicUrl ??
      (typeof window === "undefined" ? "" : window.location.origin),
  );
  const [org, setOrg] = useState("");
  const [busy, setBusy] = useState(false);
  const webhook = publicHttps(publicUrl);
  return (
    <form
      onSubmit={async (e) => {
        e.preventDefault();
        setBusy(true);
        const r = await api.githubManifest(publicUrl.trim(), org);
        if (!r) return setBusy(false);
        // GitHub's manifest flow: post the manifest from the browser.
        const form = document.createElement("form");
        form.method = "post";
        form.action = r.action;
        const field = document.createElement("input");
        field.type = "hidden";
        field.name = "manifest";
        field.value = r.manifest;
        form.appendChild(field);
        document.body.appendChild(form);
        form.submit();
      }}
    >
      <Section label="GitHub App" iconNode={MARK}>
        <Group>
          {hosted ? null : (
            <Row
              icon={LinkSimpleIcon}
              title="Dashboard URL"
              subtitle={
                webhook
                  ? "GitHub sends each push right away."
                  : "Not public. New commits are checked every minute."
              }
              right={
                <Input
                  aria-label="Dashboard URL"
                  mono
                  className="!h-8 w-56 !text-[12.5px]"
                  value={publicUrl}
                  onChange={(e) => setPublicUrl(e.target.value)}
                />
              }
            />
          )}
          <Row
            icon={BuildingsIcon}
            title="Organization"
            subtitle="Optional. Instead of your account."
            right={
              <Input
                aria-label="Organization"
                className="!h-8 w-56 !text-[12.5px]"
                value={org}
                onChange={(e) => setOrg(e.target.value.trim())}
                placeholder="acme"
              />
            }
          />
        </Group>
        <div className="flex justify-end px-1 pt-1">
          <Button
            type="submit"
            size="sm"
            disabled={busy || !/^https?:\/\/\S+$/.test(publicUrl.trim())}
          >
            <BrandMark icon={GITHUB_LOGO} size={13} />{" "}
            {busy ? "Opening GitHub" : "Create GitHub App"}
          </Button>
        </div>
        <Footnotes
          items={[
            {
              icon: InfoIcon,
              text: "Create the GitHub App once. Then each team connects its accounts in Integrations.",
            },
          ]}
        />
      </Section>
    </form>
  );
}
