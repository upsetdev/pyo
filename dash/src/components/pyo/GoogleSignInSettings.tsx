import {
  IdentificationCardIcon,
  InfoIcon,
  KeyIcon,
  LinkSimpleIcon,
  LockSimpleIcon,
  PowerIcon,
} from "@phosphor-icons/react";
import { useState } from "react";
import { siGoogle } from "simple-icons";
import { BrandMark } from "~/components/pyo/common";
import { Button } from "~/components/ui/Button";
import { ConfirmDialog } from "~/components/ui/Dialog";
import { Input, SecretInput } from "~/components/ui/Field";
import { Footnotes, Group, Row, SaveBar, Section } from "~/components/ui/Grouped";
import { CopyButton } from "~/components/ui/Table";
import { api, usePyo } from "~/lib/pyo/store";
import { toast } from "~/lib/pyo/toast";

const FIELD = "!h-8 w-64 !text-[12.5px]";

// Signing in with Google (social.rs): an OAuth client the admin makes in
// Google Cloud. Only the installation's admin sees and changes it.
export function GoogleSignInSection() {
  const s = usePyo();
  return <GoogleSignIn key={JSON.stringify(s.googleSignIn)} />;
}

function GoogleSignIn() {
  const s = usePyo();
  const saved = s.googleSignIn;
  const admin = !!s.user.isAdmin;
  const [clientId, setClientId] = useState(saved?.clientId ?? "");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [removing, setRemoving] = useState(false);
  const redirectUri =
    saved?.redirectUri ?? `${window.location.origin}/api/auth/google/callback`;
  const dirty = clientId.trim() !== (saved?.clientId ?? "") || !!secret.trim();
  return (
    <Section
      label="Sign in with Google"
      iconNode={<BrandMark icon={siGoogle} size={14} tone="brand" />}
    >
      <Group>
        <Row
          icon={LinkSimpleIcon}
          title="Authorized redirect URI"
          subtitle={redirectUri}
          right={<CopyButton value={redirectUri} />}
        />
        <Row
          icon={IdentificationCardIcon}
          title="Client ID"
          right={
            <Input
              aria-label="Client ID"
              mono
              className={FIELD}
              value={clientId}
              disabled={!admin}
              placeholder="…apps.googleusercontent.com"
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => setClientId(e.target.value)}
            />
          }
        />
        <Row
          icon={KeyIcon}
          title="Client secret"
          subtitle={saved ? "Saved. Enter a new one to replace it." : undefined}
          right={
            <SecretInput
              aria-label="Client secret"
              className={FIELD}
              value={secret}
              disabled={!admin}
              placeholder={saved ? "••••••••" : ""}
              onChange={(e) => setSecret(e.target.value)}
            />
          }
        />
        {saved && admin ? (
          <Row
            icon={PowerIcon}
            title="On"
            subtitle="The sign-in page shows Continue with Google."
            right={
              <Button
                variant="ghost"
                size="xs"
                className="text-destructive"
                onClick={() => setRemoving(true)}
              >
                Turn off
              </Button>
            }
          />
        ) : null}
      </Group>
      {admin && dirty ? (
        <SaveBar
          disabled={busy || !clientId.trim() || (!saved && !secret.trim())}
          onDiscard={() => {
            setClientId(saved?.clientId ?? "");
            setSecret("");
          }}
          onSave={async () => {
            setBusy(true);
            const res = await api.saveGoogleSignIn({
              clientId: clientId.trim(),
              clientSecret: secret.trim() || undefined,
              publicUrl: window.location.origin,
            });
            setBusy(false);
            if (res) toast({ title: "Sign in with Google is on" });
          }}
        />
      ) : null}
      <Footnotes
        items={[
          admin
            ? {
                icon: InfoIcon,
                text: "In Google Cloud, make an OAuth client of type Web application with this redirect URI.",
              }
            : {
                icon: LockSimpleIcon,
                text: "Only the installation's admin can change this.",
              },
        ]}
      />
      <ConfirmDialog
        open={removing}
        onClose={() => setRemoving(false)}
        title="Turn off sign in with Google?"
        description="The sign-in page stops showing Google. Accounts made with it sign in with a password or GitHub."
        confirmLabel="Turn off"
        onConfirm={async () => {
          setRemoving(false);
          if (await api.removeGoogleSignIn())
            toast({ title: "Sign in with Google is off" });
        }}
      />
    </Section>
  );
}
