import {
  AtIcon,
  CheckCircleIcon,
  EnvelopeSimpleIcon,
  HardDrivesIcon,
  HashIcon,
  IdentificationCardIcon,
  InfoIcon,
  KeyIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  MinusCircleIcon,
  PaperPlaneTiltIcon,
  PlugsIcon,
  PowerIcon,
  ShieldCheckIcon,
  UserIcon,
  WarningIcon,
} from "@phosphor-icons/react";
import { useId, useState } from "react";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input, Select } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";
import type { EmailSettings } from "~/lib/pyo/types";

// Outgoing email for the whole installation (every team): team invites,
// sign-in links and security notices. Only the installation's admin edits
// it. Others see whether it's on.

export function EmailSettingsSection() {
  const s = usePyo();
  return (
    <EmailPage
      key={JSON.stringify(s.email)}
      saved={s.email}
      admin={!!s.user.isAdmin}
    />
  );
}

type Security = "starttls" | "tls" | "none";

/** Common providers: the host, port and login they expect. */
const PRESETS: {
  id: string;
  label: string;
  host: string;
  port: number;
  security: Security;
  username?: string;
  note?: string;
}[] = [
  {
    id: "resend",
    label: "Resend",
    host: "smtp.resend.com",
    port: 587,
    security: "starttls",
    username: "resend",
    note: "Password: an API key.",
  },
  {
    id: "postmark",
    label: "Postmark",
    host: "smtp.postmarkapp.com",
    port: 587,
    security: "starttls",
    note: "Username and password: a server API token.",
  },
  {
    id: "sendgrid",
    label: "SendGrid",
    host: "smtp.sendgrid.net",
    port: 587,
    security: "starttls",
    username: "apikey",
    note: "Password: an API key.",
  },
  {
    id: "mailgun",
    label: "Mailgun",
    host: "smtp.mailgun.org",
    port: 587,
    security: "starttls",
    note: "Use the domain's SMTP login.",
  },
  {
    id: "ses",
    label: "Amazon SES",
    host: "email-smtp.us-east-1.amazonaws.com",
    port: 587,
    security: "starttls",
    note: "Set your region in the host. Use SMTP credentials.",
  },
  {
    id: "gmail",
    label: "Google Workspace / Gmail",
    host: "smtp.gmail.com",
    port: 587,
    security: "starttls",
    note: "Password: an app password.",
  },
];

const SECURITY: { value: Security; label: string; port: string }[] = [
  { value: "starttls", label: "STARTTLS (587)", port: "587" },
  { value: "tls", label: "TLS (465)", port: "465" },
  { value: "none", label: "None", port: "25" },
];

/** A field on a row's right. */
const FIELD = "!h-8 w-56 !text-[12.5px]";

function EmailPage({
  saved,
  admin,
}: {
  saved: EmailSettings | null;
  admin: boolean;
}) {
  // What the form starts from, and what Discard goes back to.
  const initial = {
    preset: PRESETS.find((p) => p.host === saved?.host)?.id ?? "custom",
    host: saved?.host ?? "",
    port: String(saved?.port ?? 587),
    security: (saved?.security ?? "starttls") as Security,
    username: saved?.username ?? "",
    fromName: saved?.fromName ?? "Pyo",
    fromEmail: saved?.fromEmail ?? "",
    publicUrl:
      saved?.publicUrl ??
      (typeof window === "undefined" ? "" : window.location.origin),
  };
  const [preset, setPreset] = useState(initial.preset);
  const [host, setHost] = useState(initial.host);
  const [port, setPort] = useState(initial.port);
  const [security, setSecurity] = useState<Security>(initial.security);
  const [username, setUsername] = useState(initial.username);
  const [password, setPassword] = useState("");
  const [fromName, setFromName] = useState(initial.fromName);
  const [fromEmail, setFromEmail] = useState(initial.fromEmail);
  const [publicUrl, setPublicUrl] = useState(initial.publicUrl);
  const [touched, setTouched] = useState(false);
  const [busy, setBusy] = useState<"save" | "test" | null>(null);
  const [removing, setRemoving] = useState(false);
  const id = useId();

  const errors = {
    host:
      !host.trim() || /\s/.test(host.trim())
        ? "Enter the server's host name."
        : "",
    port:
      !/^\d+$/.test(port) || +port < 1 || +port > 65535 ? "1 to 65535." : "",
    fromEmail: !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(fromEmail.trim())
      ? "Enter a valid address."
      : "",
    publicUrl: !/^https?:\/\/\S+$/.test(publicUrl.trim())
      ? "Starts with http:// or https://."
      : "",
  };
  const invalid = Object.values(errors).some(Boolean);
  const dirty =
    host !== initial.host ||
    port !== initial.port ||
    security !== initial.security ||
    username !== initial.username ||
    !!password ||
    fromName !== initial.fromName ||
    fromEmail !== initial.fromEmail ||
    publicUrl !== initial.publicUrl;
  const presetInfo = PRESETS.find((p) => p.id === preset);
  const err = (k: keyof typeof errors) =>
    touched ? errors[k] || undefined : undefined;
  /** A field's line: what's wrong with it once Save was tried, or its note. */
  const line = (k: keyof typeof errors, text: string) =>
    err(k) ? (
      <span id={`${id}-${k}`} className="text-destructive">
        {err(k)}
      </span>
    ) : (
      text
    );
  /** Ties a field to its error, as a label would. */
  const invalidProps = (k: keyof typeof errors) =>
    err(k)
      ? { "aria-invalid": true, "aria-describedby": `${id}-${k}` }
      : {};

  const save = async () => {
    setTouched(true);
    if (invalid) return;
    setBusy("save");
    const res = await api.saveEmailSettings({
      host: host.trim(),
      port: +port,
      security,
      username: username.trim(),
      password: password || undefined,
      fromEmail: fromEmail.trim(),
      fromName: fromName.trim(),
      publicUrl: publicUrl.trim(),
    });
    setBusy(null);
    if (res) {
      setPassword("");
      toast({
        title: "Email settings saved",
        description: "Send a test email to check them.",
      });
    }
  };

  const status = (
    <Section>
      <Group>
        <Row
          iconNode={
            saved ? (
              <CheckCircleIcon size={15} weight="fill" className="text-success" />
            ) : (
              <MinusCircleIcon size={15} />
            )
          }
          title={saved ? "Email is set up" : "Email isn't set up"}
          subtitle={
            saved
              ? `Emails are sent from ${saved.fromEmail}.`
              : "No emails are sent. Share sign-up links yourself."
          }
          right={
            saved && admin ? (
              <Button
                variant="secondary"
                size="sm"
                disabled={dirty || busy !== null}
                title={dirty ? "Save your changes first" : undefined}
                onClick={async () => {
                  setBusy("test");
                  const res = await api.sendTestEmail();
                  setBusy(null);
                  if (res)
                    toast({
                      title: "Test email sent",
                      description: `Check ${res.to}.`,
                    });
                }}
              >
                <EnvelopeSimpleIcon size={13} />{" "}
                {busy === "test" ? "Sending" : "Send test email"}
              </Button>
            ) : undefined
          }
        />
      </Group>
      <Footnotes
        items={[
          { icon: InfoIcon, text: "Used for invites and notifications." },
          ...(admin || saved
            ? []
            : [
                {
                  icon: LockSimpleIcon,
                  text: "The installation's admin can set it up.",
                },
              ]),
        ]}
      />
    </Section>
  );

  if (!admin) return status;

  return (
    <form
      className="space-y-7"
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        void save();
      }}
    >
      {status}

      <Section label="SMTP server" icon={HardDrivesIcon}>
        <Group>
          <Row
            icon={PlugsIcon}
            title="Provider"
            subtitle={presetInfo?.note ?? "A provider fills in the host, port and encryption."}
            right={
              <Select
                aria-label="Provider"
                className="w-56"
                value={preset}
                onChange={(e) => {
                  const next = PRESETS.find((x) => x.id === e.target.value);
                  setPreset(e.target.value);
                  if (!next) return;
                  setHost(next.host);
                  setPort(String(next.port));
                  setSecurity(next.security);
                  if (next.username) setUsername(next.username);
                }}
              >
                <option value="custom">Other SMTP server</option>
                {PRESETS.map((x) => (
                  <option key={x.id} value={x.id}>
                    {x.label}
                  </option>
                ))}
              </Select>
            }
          />
          <Row
            icon={HardDrivesIcon}
            title="Host"
            subtitle={line("host", "The server's host name.")}
            right={
              <Input
                aria-label="Host"
                {...invalidProps("host")}
                mono
                className={FIELD}
                value={host}
                onChange={(e) => setHost(e.target.value)}
                placeholder="smtp.example.com"
                autoComplete="off"
              />
            }
          />
          <Row
            icon={HashIcon}
            title="Port"
            subtitle={line("port", "1 to 65535.")}
            right={
              <Input
                aria-label="Port"
                {...invalidProps("port")}
                mono
                className={FIELD}
                inputMode="numeric"
                value={port}
                onChange={(e) => setPort(e.target.value.replace(/\D/g, ""))}
              />
            }
          />
          <Row
            icon={ShieldCheckIcon}
            title="Encryption"
            subtitle="Sets the port to match."
            right={
              <Select
                aria-label="Encryption"
                className="w-56"
                value={security}
                onChange={(e) => {
                  const next = SECURITY.find((x) => x.value === e.target.value);
                  if (!next) return;
                  setSecurity(next.value);
                  setPort(next.port);
                }}
              >
                {SECURITY.map((x) => (
                  <option key={x.value} value={x.value}>
                    {x.label}
                  </option>
                ))}
              </Select>
            }
          />
          <Row
            icon={UserIcon}
            title="Username"
            subtitle="Optional."
            right={
              <Input
                aria-label="Username"
                className={FIELD}
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                autoComplete="off"
              />
            }
          />
          <Row
            icon={KeyIcon}
            title="Password"
            subtitle={
              saved?.passwordSet && !password
                ? "Saved. Leave empty to keep it."
                : "Optional."
            }
            right={
              <Input
                aria-label="Password"
                className={FIELD}
                type="password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder={saved?.passwordSet ? "••••••••••" : ""}
                autoComplete="new-password"
              />
            }
          />
        </Group>
      </Section>

      <Section label="Sender" icon={PaperPlaneTiltIcon}>
        <Group>
          <Row
            icon={IdentificationCardIcon}
            title="From name"
            subtitle="The sender's name on each email."
            right={
              <Input
                aria-label="From name"
                className={FIELD}
                value={fromName}
                onChange={(e) => setFromName(e.target.value)}
                placeholder="Pyo"
              />
            }
          />
          <Row
            icon={AtIcon}
            title="From address"
            subtitle={line("fromEmail", "A domain your provider lets you send from.")}
            right={
              <Input
                aria-label="From address"
                {...invalidProps("fromEmail")}
                className={FIELD}
                type="email"
                value={fromEmail}
                onChange={(e) => setFromEmail(e.target.value)}
                placeholder="pyo@example.com"
              />
            }
          />
          <Row
            icon={LinkSimpleIcon}
            title="Dashboard URL"
            subtitle={line("publicUrl", "The address your team opens Pyo at.")}
            right={
              <Input
                aria-label="Dashboard URL"
                {...invalidProps("publicUrl")}
                mono
                className={FIELD}
                value={publicUrl}
                onChange={(e) => setPublicUrl(e.target.value)}
                placeholder="https://pyo.example.com"
              />
            }
          />
        </Group>
        {dirty ? (
          <SaveBar
            disabled={busy !== null}
            onDiscard={() => {
              setPreset(initial.preset);
              setHost(initial.host);
              setPort(initial.port);
              setSecurity(initial.security);
              setUsername(initial.username);
              setPassword("");
              setFromName(initial.fromName);
              setFromEmail(initial.fromEmail);
              setPublicUrl(initial.publicUrl);
              setTouched(false);
            }}
            onSave={() => void save()}
          />
        ) : null}
      </Section>
      {/* Enter in a field saves, as with a Save button in the form. */}
      <button type="submit" hidden disabled={!dirty || busy !== null} />

      {saved ? (
        <Section label="Danger zone" icon={WarningIcon} tone="danger">
          <Group>
            <Row
              icon={PowerIcon}
              title="Turn off email"
              subtitle="Invites still work, without emails."
              right={
                <Button
                  variant="secondary"
                  size="sm"
                  className="text-destructive"
                  onClick={() => setRemoving(true)}
                >
                  Turn off
                </Button>
              }
            />
          </Group>
        </Section>
      ) : null}

      <ConfirmDialog
        open={removing}
        onClose={() => setRemoving(false)}
        title="Turn off email?"
        description="Email stops for every team."
        confirmLabel="Turn off"
        onConfirm={async () => {
          if (await api.removeEmailSettings())
            toast({ title: "Email turned off" });
        }}
      />
    </form>
  );
}
