import {
  CrownIcon,
  DotsThreeIcon,
  EnvelopeSimpleIcon,
  KeyIcon,
  LinkIcon,
  PaperPlaneTiltIcon,
  ShieldCheckIcon,
  UserMinusIcon,
  UserPlusIcon,
  UsersThreeIcon,
} from "@phosphor-icons/react";
import { Badge, LabelRow, TitleCount } from "~/components/ui/Badge";
import { createFileRoute } from "@tanstack/react-router";
import { UserAvatar } from "~/components/ui/UserAvatar";
import { useState } from "react";
import { TimeAgo } from "~/components/pyo/common";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Select } from "~/components/ui/Field";
import { Menu } from "~/components/ui/Menu";
import { Footnotes, Group, GroupedPage, Row, Section } from "~/components/ui/Grouped";
import { seo } from "~/lib/seo";
import { copyText } from "~/lib/pyo/clipboard";
import { api, membersIn, roleIn, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Role, TeamMember } from "~/lib/pyo/types";
import {
  copyInviteLink,
  InviteDialog,
  ROLE_ICONS,
  ROLES,
} from "~/components/pyo/InviteDialog";


export const Route = createFileRoute("/_app/$team/members")({
  head: () => ({ meta: seo({ title: "Members" }) }),
  component: Members,
});

function Members() {
  const s = usePyo();
  const members = membersIn(s);
  const [inviting, setInviting] = useState(false);
  const [removing, setRemoving] = useState<TeamMember | null>(null);
  const owners = members.filter((m) => m.role === "owner").length;
  const owner = roleIn(s) === "owner";
  // A link to choose a new password: emailed, or copied to pass on.
  const resetSignIn = async (m: TeamMember) => {
    const r = await api.resetMemberSignIn(m.id);
    if (!r) return;
    if (r.emailed || !r.link) {
      toast({ title: `Sign-in link sent to ${m.email}` });
      return;
    }
    const url = `${window.location.origin}${r.link}`;
    try {
      await copyText(url);
      toast({
        title: "Sign-in link copied",
        description: `Send it to ${m.email}. It works once, for 30 minutes.`,
      });
    } catch {
      toast({ tone: "error", title: "Couldn't copy", description: url });
    }
  };
  const memberRow = (m: TeamMember) => {
    const lastOwner = m.role === "owner" && owners === 1;
    return (
      <Row
        key={m.id}
        iconNode={<UserAvatar name={m.name} email={m.email} gravatar={m.gravatar} size={32} />}
        bareIcon
        title={m.name || m.email}
        subtitle={
          m.name ? (
            <LabelRow>
              <span className="truncate">{m.email}</span>
              <Badge>
                <span>
                  {m.status === "invited" ? "Invited " : "Joined "}
                  <TimeAgo at={m.joinedAt} />
                </span>
              </Badge>
            </LabelRow>
          ) : (
            <>
              {m.status === "invited" ? "Invited " : "Joined "}
              <TimeAgo at={m.joinedAt} />
            </>
          )
        }
        right={
          <>
            <Select
              className="w-32"
              value={m.role}
              disabled={lastOwner}
              aria-label={`Role of ${m.email}`}
              onChange={(e) => {
                api.updateMemberRole(m.id, e.target.value as Role);
                toast({ title: `${m.name || m.email} is now ${e.target.value}` });
              }}
            >
              {ROLES.map((r) => (
                <option key={r.value} value={r.value}>
                  {r.label}
                </option>
              ))}
            </Select>
            <Menu
              label={`Actions for ${m.email}`}
              items={[
                ...(m.status === "invited"
                  ? [
                      {
                        label: "Resend invite",
                        icon: <PaperPlaneTiltIcon size={14} />,
                        disabled: !s.email,
                        hint: s.email ? undefined : "Email isn't set up",
                        onSelect: async () => {
                          const r = await api.resendInvite(m.id);
                          if (r) toast({ title: `Invite sent to ${m.email}` });
                        },
                      },
                      {
                        label: "Copy invite link",
                        icon: <LinkIcon size={14} />,
                        onSelect: async () => {
                          const r = await api.resendInvite(m.id, false);
                          if (r) await copyInviteLink(r.link);
                        },
                      },
                      { type: "separator" as const },
                    ]
                  : owner && m.email !== s.user.email
                    ? [
                        {
                          label: "Reset sign-in",
                          icon: <KeyIcon size={14} />,
                          onSelect: () => void resetSignIn(m),
                        },
                        { type: "separator" as const },
                      ]
                    : []),
                {
                  label: m.status === "invited" ? "Revoke invite" : "Remove member",
                  icon: <UserMinusIcon size={14} />,
                  danger: true,
                  disabled: lastOwner,
                  hint: lastOwner ? "Last owner" : undefined,
                  onSelect: () => setRemoving(m),
                },
              ]}
              trigger={(t) => (
                <Button {...t} variant="ghost" size="icon" className="h-7 w-7">
                  <DotsThreeIcon size={16} weight="bold" />
                </Button>
              )}
            />
          </>
        }
      />
    );
  };
  const active = members.filter((m) => m.status !== "invited");
  const invited = members.filter((m) => m.status === "invited");
  return (
    <GroupedPage
      title="Members"
      actions={
        <Button size="xs" variant="secondary" onClick={() => setInviting(true)}>
          <UserPlusIcon size={12} /> Invite
        </Button>
      }
    >
      <Section label={<TitleCount n={active.length}>Active</TitleCount>} icon={UsersThreeIcon}>
        <Group>{active.map(memberRow)}</Group>
        {owners === 1 ? (
          <Footnotes items={[{ icon: CrownIcon, text: "A team always keeps one owner, so the last owner's role can't change." }]} />
        ) : null}
      </Section>
      {invited.length ? (
        <Section label={<TitleCount n={invited.length}>Invited</TitleCount>} icon={EnvelopeSimpleIcon}>
          <Group>{invited.map(memberRow)}</Group>
        </Section>
      ) : null}
      <Section label="Roles" icon={ShieldCheckIcon}>
        <Group>
          {ROLES.map((r) => (
            <Row key={r.value} icon={ROLE_ICONS[r.value]} title={r.label} subtitle={r.body} />
          ))}
        </Group>
      </Section>
      <InviteDialog open={inviting} onClose={() => setInviting(false)} />
      <ConfirmDialog
        open={!!removing}
        onClose={() => setRemoving(null)}
        title={`Remove ${removing?.name || removing?.email}?`}
        description={`Removes ${removing?.name || removing?.email || ""} from this team. They lose access to it.`}
        confirmLabel="Remove"
        onConfirm={() => {
          if (!removing) return;
          api.removeMember(removing.id);
          toast({ title: `Removed ${removing.email}` });
        }}
      />
    </GroupedPage>
  );
}
