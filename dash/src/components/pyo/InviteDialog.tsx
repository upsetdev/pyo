import {
  CodeIcon,
  CrownIcon,
  EnvelopeSimpleIcon,
  EyeIcon,
  type Icon,
  LinkSimpleIcon,
  ShieldStarIcon,
  UserCheckIcon,
} from "@phosphor-icons/react";
import { useState } from "react";
import { Button } from "~/components/ui/Button";
import { Dialog } from "~/components/ui/Dialog";
import { ChoiceRow, Footnotes, Group, Section } from "~/components/ui/Grouped";
import { copyText } from "~/lib/pyo/clipboard";
import { api, membersIn, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { Role } from "~/lib/pyo/types";
import { useHeld } from "~/lib/pyo/useHeld";

export const ROLES: { value: Role; label: string; body: string }[] = [
  {
    value: "owner",
    label: "Owner",
    body: "Full control, including deleting the team.",
  },
  {
    value: "admin",
    label: "Admin",
    body: "Manage members, clusters and every project.",
  },
  {
    value: "developer",
    label: "Developer",
    body: "Deploy and configure services.",
  },
  { value: "viewer", label: "Viewer", body: "Read-only access." },
];

/** Each role's icon, wherever roles are listed. */
export const ROLE_ICONS: Record<Role, Icon> = {
  owner: CrownIcon,
  admin: ShieldStarIcon,
  developer: CodeIcon,
  viewer: EyeIcon,
};

/** The sign-up link for an invited address, on this dashboard. */
export async function copyInviteLink(link: string) {
  const url = /^https?:/.test(link) ? link : `${window.location.origin}${link}`;
  try {
    await copyText(url);
    toast({ title: "Invite link copied" });
  } catch {
    toast({ tone: "error", title: "Couldn't copy", description: url });
  }
}

export function InviteDialog({
  open,
  onClose,
}: {
  open: boolean;
  onClose: () => void;
}) {
  const s = usePyo();
  const [email, setEmail] = useState("");
  const [role, setRole] = useState<Role>("developer");
  const [touched, setTouched] = useState(false);
  const [sending, setSending] = useState(false);
  const exists = membersIn(s).some(
    (m) => m.email.toLowerCase() === email.trim().toLowerCase(),
  );
  // Held from Send on: the invite is in the store at once, and mustn't read
  // as already there while it's sent. A refused one stays in the store for a
  // moment more, so the hold lasts until the address is edited.
  const [sent, setSent] = useState(false);
  const error = useHeld(
    !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email.trim())
      ? "Enter a valid email address."
      : exists
        ? "Already a member or invited."
        : "",
    sent,
  );
  const close = () => {
    setEmail("");
    setTouched(false);
    setSent(false);
    onClose();
  };
  return (
    <Dialog
      open={open}
      onClose={close}
      title="Invite member"
      width="max-w-md"
      bare
      onSubmit={async () => {
        setTouched(true);
        if (error || sending) return;
        const address = email.trim().toLowerCase();
        setSending(true);
        setSent(true);
        const r = await api.inviteMember(address, role);
        setSending(false);
        if (!r) return;
        close();
        if (r.emailed) toast({ title: `Invite emailed to ${address}` });
        else {
          await copyInviteLink(r.link);
          toast({
            tone: r.emailError ? "error" : "info",
            title: r.emailError ?? `Invited ${address}`,
            description: "The sign-up link is copied. Send it to them.",
          });
        }
      }}
      footer={
        <>
          <Button variant="ghost" size="sm" onClick={close}>
            Cancel
          </Button>
          <Button type="submit" size="sm" disabled={sending}>
            {sending ? "Sending…" : s.email ? "Send invite" : "Invite"}
          </Button>
        </>
      }
    >
      <Section label="Email">
        <label
          className={`flex h-11 items-center gap-2.5 rounded-xl bg-card px-3 ring-1 transition-shadow focus-within:ring-2 focus-within:ring-primary/60 ${touched && error ? "ring-destructive/70" : "ring-card-border"}`}
        >
          <EnvelopeSimpleIcon size={16} className="shrink-0 text-muted-foreground" aria-hidden />
          <input
            type="email"
            aria-label="Email"
            aria-invalid={touched && !!error}
            autoFocus
            value={email}
            onChange={(e) => {
              setEmail(e.target.value);
              setSent(false);
            }}
            placeholder="teammate@company.com"
            className="min-w-0 flex-1 bg-transparent text-[13.5px] text-foreground outline-none placeholder:text-muted-foreground/70"
          />
        </label>
        {touched && error ? <p className="px-1 text-[12px] text-destructive">{error}</p> : null}
      </Section>
      <Section label="Role">
        <Group>
          <div role="radiogroup" aria-label="Role" className="[&>*+*]:border-t [&>*+*]:border-divider">
            {ROLES.filter((r) => r.value !== "owner").map((r) => (
              <ChoiceRow
                key={r.value}
                name="invite-role"
                value={r.value}
                checked={role === r.value}
                onSelect={(v) => setRole(v as Role)}
                icon={ROLE_ICONS[r.value]}
                title={r.label}
                subtitle={r.body}
              />
            ))}
          </div>
        </Group>
        <Footnotes
          items={[
            s.email
              ? { icon: EnvelopeSimpleIcon, text: "They get an email with a link to join." }
              : { icon: LinkSimpleIcon, text: "Email isn't set up, so you get a sign-up link to send them." },
            { icon: UserCheckIcon, text: "Someone who already has an account here is added right away." },
          ]}
        />
      </Section>
    </Dialog>
  );
}
