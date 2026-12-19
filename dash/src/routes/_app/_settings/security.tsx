import { createFileRoute } from "@tanstack/react-router";
import { useState } from "react";
import { GoogleSignInSection } from "~/components/pyo/GoogleSignInSettings";
import { useHosted } from "~/components/pyo/Managed";
import {
  ClockCounterClockwiseIcon,
  DeviceMobileIcon,
  InfoIcon,
  ListMagnifyingGlassIcon,
  LockSimpleIcon,
  MapPinIcon,
  ShareNetworkIcon,
  SignInIcon,
  UsersIcon,
} from "@phosphor-icons/react";
import { Select, Switch, Textarea } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import { SettingsSection } from "../_settings";

export const Route = createFileRoute("/_app/_settings/security")({
  component: () => (
    <SettingsSection>
      <SecuritySettingsSection />
    </SettingsSection>
  ),
});

const DAYS = [90, 180, 365, 730];

/** The addresses as typed: one per line (commas and spaces work too). */
function addressList(text: string) {
  return text
    .split(/[\s,]+/)
    .map((a) => a.trim())
    .filter(Boolean);
}

const READ_ONLY = "Only the installation's admin can change this.";

/** Where admins may sign in from: the tailnet and IP addresses. A hosted Pyo too. */
function AdminSignIn() {
  const s = usePyo();
  const saved = s.adminSignIn;
  const admin = !!s.user.isAdmin && !!saved;
  const [tailnet, setTailnet] = useState(saved?.tailnet ?? false);
  const [text, setText] = useState((saved?.addresses ?? []).join("\n"));
  const [busy, setBusy] = useState(false);
  const list = addressList(text);
  const dirty =
    !!saved && (tailnet !== saved.tailnet || list.join("\n") !== saved.addresses.join("\n"));
  return (
    <Section label="Admin sign-in" icon={SignInIcon}>
      <Group>
        {saved?.tailnetAvailable || saved?.tailnet ? (
          <Row
            icon={ShareNetworkIcon}
            title="Tailnet"
            subtitle="Devices on your tailnet."
            right={<Switch ariaLabel="Tailnet" checked={tailnet} disabled={!admin} onChange={setTailnet} />}
          />
        ) : null}
        <Row
          icon={MapPinIcon}
          title="IP addresses"
          subtitle={saved?.here ? `One per line. Yours is ${saved.here}.` : "One per line."}
        >
          <Textarea
            aria-label="IP addresses"
            rows={3}
            value={text}
            disabled={!admin}
            spellCheck={false}
            placeholder={"203.0.113.7\n2001:db8::/48"}
            className="font-mono text-[12px]"
            onChange={(e) => setText(e.target.value)}
          />
        </Row>
      </Group>
      {admin && dirty ? (
        <SaveBar
          disabled={busy}
          onDiscard={() => {
            setTailnet(saved?.tailnet ?? false);
            setText((saved?.addresses ?? []).join("\n"));
          }}
          onSave={async () => {
            setBusy(true);
            const res = await api.saveAdminSignIn({ tailnet, addresses: list });
            setBusy(false);
            if (res) {
              setText(res.addresses.join("\n"));
              toast({ title: "Admin sign-in saved" });
            }
          }}
        />
      ) : null}
      <Footnotes
        items={[
          !admin
            ? { icon: LockSimpleIcon, text: READ_ONLY }
            : saved?.anywhere
              ? { icon: InfoIcon, text: "PYO_ADMIN_SIGNIN_ANYWHERE is set, so admins can sign in from anywhere." }
              : { icon: InfoIcon, text: "With no tailnet and no addresses, admins can sign in from anywhere." },
        ]}
      />
    </Section>
  );
}

function SecuritySettingsSection() {
  const s = usePyo();
  const hosted = useHosted();
  const saved = s.securitySettings ?? { requireTwoFactor: false, auditDays: 365 };
  const admin = !!s.user.isAdmin && !hosted;
  const mine = !!s.user.twoFactor?.enabled;
  // A shorter pick deletes older entries, so it's saved with Save, not on change.
  const [days, setDays] = useState(saved.auditDays);
  const note = hosted
    ? [{ icon: InfoIcon, text: "This Pyo keeps the audit log a year. Its staff always use two-factor." }]
    : admin
      ? []
      : [{ icon: LockSimpleIcon, text: READ_ONLY }];
  return (
    <>
      <Section label="Accounts" icon={UsersIcon}>
        <Group>
          <Row
            icon={DeviceMobileIcon}
            title="Require two-factor for everyone"
            subtitle={
              admin && !saved.requireTwoFactor && !mine
                ? "Turn it on for your own account first, in your profile."
                : "Accounts without it can only open their profile."
            }
            right={
              <Switch
                ariaLabel="Require two-factor for everyone"
                checked={saved.requireTwoFactor}
                disabled={!admin || (!saved.requireTwoFactor && !mine)}
                onChange={async (on) => {
                  if (await api.saveSecuritySettings({ ...saved, requireTwoFactor: on }))
                    toast({ title: on ? "Two-factor required" : "Two-factor not required" });
                }}
              />
            }
          />
        </Group>
        <Footnotes items={note} />
      </Section>
      <GoogleSignInSection />
      <AdminSignIn />
      <Section label="Audit log" icon={ListMagnifyingGlassIcon}>
        <Group>
          <Row
            icon={ClockCounterClockwiseIcon}
            title="Keep entries"
            subtitle="Teams choose what it keeps of addresses."
            right={
              <Select
                aria-label="Keep entries"
                className="w-40"
                value={String(hosted ? 365 : days)}
                disabled={!admin}
                onChange={(e) => setDays(Number(e.target.value))}
              >
                {DAYS.map((n) => (
                  <option key={n} value={n}>
                    {n === 365 ? "1 year" : n === 730 ? "2 years" : `${n} days`}
                  </option>
                ))}
              </Select>
            }
          />
        </Group>
        {admin && days !== saved.auditDays ? (
          <SaveBar
            onDiscard={() => setDays(saved.auditDays)}
            onSave={async () => {
              if (await api.saveSecuritySettings({ ...saved, auditDays: days }))
                toast({ title: "Audit log retention saved" });
            }}
          />
        ) : null}
        <Footnotes items={note} />
      </Section>
    </>
  );
}
