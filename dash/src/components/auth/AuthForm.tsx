import { fieldState } from "~/components/ui/fieldStyles";
import { ArrowRightIcon, FingerprintIcon } from "@phosphor-icons/react";
import { Link } from "@tanstack/react-router";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { siGithub, siGoogle } from "simple-icons";
import { BrandMark } from "~/components/pyo/common";
import { site } from "~/config/site";
import { auth, needsCode, type SignInProvider } from "~/lib/pyo/backend";
import {
  passkeyAutofillSupported,
  passkeyCancelled,
  passkeysSupported,
  signInWithPasskey,
} from "~/lib/pyo/passkey";
import type { User } from "~/lib/pyo/types";
import { safeNextPath } from "~/lib/validation";
import { Alert } from "../ui/Alert";
import { Badge, LabelRow } from "../ui/Badge";
import { Button, buttonClass } from "../ui/Button";
import { CodeStep } from "./CodeStep";

export const labelClass = "mb-1.5 block text-[12.5px] font-medium text-foreground";

export const inputClass =
  `h-11 w-full rounded-full px-4 text-[14px] placeholder:text-muted-foreground/80 ${fieldState}`;

/** Why a Google or GitHub sign-in came back to /login (social.rs). */
const SIGN_IN_ERRORS: Record<string, string> = {
  unavailable: "That sign-in isn't set up on this Pyo.",
  expired: "That sign-in took too long or started in another browser. Try again.",
  denied: "The sign-in was cancelled.",
  failed: "That sign-in didn't work. Try again.",
  "no-email": "That account has no verified email. Verify one there, then try again.",
  "github-email":
    "Pyo's GitHub App can't read email addresses yet. An admin adds the Email addresses permission to it.",
  closed: "No account uses that email, and sign-up is closed. Ask a team owner to invite you.",
  "invite-email": "This invite is for another email address. Sign in with the account that has it.",
};

const PROVIDERS: { id: SignInProvider; label: string; icon: typeof siGoogle; tone: "brand" | "mono" }[] = [
  { id: "google", label: "Google", icon: siGoogle, tone: "brand" },
  { id: "github", label: "GitHub", icon: siGithub, tone: "mono" },
];

/** A sign-in that came back from Google or GitHub needing its code (`#challenge=`). */
function challengeFromHash() {
  return /^#challenge=([\w-]+)$/.exec(window.location.hash)?.[1] ?? null;
}

/** Sign in or create an account with an email and password (the Rust API checks both), Google or GitHub. */
export function AuthForm({
  intent,
  next,
  invite,
  signInError,
}: {
  intent: "login" | "signup";
  next?: string;
  /** An invite link's secret. */
  invite?: string;
  /** Why a Google or GitHub sign-in came back here. */
  signInError?: string;
}) {
  const signup = intent === "signup";
  const [name, setName] = useState("");
  const [email, setEmail] = useState("");
  const [invited, setInvited] = useState<{
    email: string;
    team: string;
  } | null>(null);
  const [password, setPassword] = useState("");
  const [error, setError] = useState(
    signInError ? (SIGN_IN_ERRORS[signInError] ?? SIGN_IN_ERRORS.failed) : "",
  );
  const [loading, setLoading] = useState(false);
  const [signupOpen, setSignupOpen] = useState(true);
  const [canReset, setCanReset] = useState(false);
  const [canPasskey, setCanPasskey] = useState(false);
  const [providers, setProviders] = useState<SignInProvider[]>([]);
  const [ready, setReady] = useState(false);
  /** The password (or Google, GitHub) was right and two-factor is on: the code comes next. */
  const [challenge, setChallenge] = useState<string | null>(challengeFromHash);
  const autofill = useRef<AbortController | null>(null);

  // The challenge is read: off the address bar and its history.
  useEffect(() => {
    if (challengeFromHash())
      history.replaceState(history.state, "", window.location.pathname + window.location.search);
  }, []);

  useEffect(() => {
    auth
      .config(invite)
      .then((c) => {
        setSignupOpen(c.signupOpen);
        setCanReset(!!c.passwordReset);
        setInvited(c.invite);
        setProviders(c.signInWith ?? []);
        if (c.invite) setEmail(c.invite.email);
      })
      .catch(() => undefined)
      .finally(() => setReady(true));
  }, [invite]);

  // Passkeys: a button, and offered in the email field where the browser can.
  useEffect(() => {
    if (signup || !passkeysSupported()) return;
    setCanPasskey(true);
    let stopped = false;
    void passkeyAutofillSupported().then(async (ok) => {
      if (!ok || stopped) return;
      const ctl = new AbortController();
      autofill.current = ctl;
      try {
        done(await signInWithPasskey(ctl.signal));
      } catch (e) {
        if (!ctl.signal.aborted && !passkeyCancelled(e))
          setError(e instanceof Error ? e.message : "That passkey didn't work.");
      }
    });
    return () => {
      stopped = true;
      autofill.current?.abort();
    };
  }, [signup]);

  function done(user: User) {
    // A full load so the dashboard starts from a fresh snapshot.
    // Signing up with nowhere else to go: onboarding, this once.
    const to = safeNextPath(next);
    window.location.assign(
      user.mustSetUp
        ? "/setup"
        : signup && !invite && to === "/"
          ? "/?onboarding=1"
          : to,
    );
  }

  async function passkey() {
    autofill.current?.abort();
    setLoading(true);
    setError("");
    try {
      done(await signInWithPasskey());
    } catch (e) {
      if (!passkeyCancelled(e))
        setError(e instanceof Error ? e.message : "That passkey didn't work.");
      setLoading(false);
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    const address = email.trim().toLowerCase();
    if (signup && !name.trim()) return setError("Enter your name.");
    if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(address))
      return setError("Enter a valid email address.");
    if (signup && password.length < 10)
      return setError("Use at least 10 characters for the password.");
    if (!password) return setError("Enter your password.");
    setLoading(true);
    setError("");
    try {
      const res = signup
        ? await auth.signup(name.trim(), address, password, invite)
        : await auth.login(address, password);
      if (needsCode(res)) {
        setChallenge(res.challenge);
        setLoading(false);
        return;
      }
      done(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : "That didn't work. Try again.");
      setLoading(false);
    }
  }

  if (challenge)
    return (
      <CodeStep
        challenge={challenge}
        onDone={done}
        onRestart={(why) => {
          setChallenge(null);
          setPassword("");
          setError(why);
        }}
      />
    );

  return (
    <>
      <div className="text-center">
        <h1 className="text-[22px] font-semibold tracking-tight text-foreground">
          {signup
            ? invited
              ? `Join ${invited.team}`
              : "Create your account"
            : `Sign in to ${site.name}`}
        </h1>
        <p className="mt-1.5 text-[13.5px] text-muted-foreground">
          {signup
            ? invited
              ? "Create an account with this email to join."
              : "You'll start with a team of your own."
            : "Welcome back."}
        </p>
      </div>

      {/* Unseen until the config says what to show, so nothing moves. Still focusable. */}
      <div className={ready ? undefined : "pointer-events-none opacity-0"}>
        {signup && !signupOpen ? (
          <div className="mt-8">
            <Alert>
              {invite
                ? "This invite link has expired or was replaced. Ask for a new one."
                : "Sign-up is closed. Ask a team owner to invite you."}
            </Alert>
          </div>
        ) : (
          <>
            {providers.length ? (
              <div className="mt-8 space-y-2.5">
                {PROVIDERS.filter((p) => providers.includes(p.id)).map((p) => (
                  <a
                    key={p.id}
                    href={auth.signInWithUrl(p.id, {
                      // An invite to an account that exists is accepted on its page.
                      next: signup && invite ? `/invite?${new URLSearchParams({ invite })}` : next,
                      invite,
                    })}
                    className={buttonClass("secondary", "lg", "w-full")}
                  >
                    <BrandMark icon={p.icon} size={16} tone={p.tone} />
                    Continue with {p.label}
                  </a>
                ))}
                <div className="flex items-center gap-3 pt-3 text-[12px] text-muted-foreground">
                  <span className="h-px flex-1 bg-border" />
                  or with email
                  <span className="h-px flex-1 bg-border" />
                </div>
              </div>
            ) : null}
            <form
              onSubmit={submit}
              noValidate
              className={`${providers.length ? "mt-4" : "mt-8"} space-y-4`}
            >
              {signup ? (
                <div>
                  <label htmlFor="name" className={labelClass}>
                    Name
                  </label>
                  <input
                    id="name"
                    className={inputClass}
                    value={name}
                    onChange={(e) => setName(e.target.value)}
                    placeholder="Ada Lovelace"
                    autoComplete="name"
                    autoFocus
                  />
                </div>
              ) : null}
              <div>
                <label htmlFor="email" className={labelClass}>
                  Email
                </label>
                <input
                  id="email"
                  className={inputClass}
                  value={email}
                  onChange={(e) => setEmail(e.target.value)}
                  readOnly={!!invited}
                  placeholder="you@example.com"
                  type="email"
                  autoComplete={signup ? "email" : "username webauthn"}
                  autoFocus={!signup}
                />
              </div>
              <div>
                <div className="flex items-baseline justify-between">
                  <label htmlFor="password" className={labelClass}>
                    {signup ? (
                      <LabelRow>
                        Password
                        <Badge>10+ characters</Badge>
                      </LabelRow>
                    ) : (
                      "Password"
                    )}
                  </label>
                  {!signup && canReset ? (
                    <Link
                      to="/forgot-password"
                      className="text-[12.5px] text-muted-foreground transition hover:text-primary"
                    >
                      Forgot password?
                    </Link>
                  ) : null}
                </div>
                <input
                  id="password"
                  className={inputClass}
                  value={password}
                  onChange={(e) => setPassword(e.target.value)}
                  type="password"
                  autoComplete={signup ? "new-password" : "current-password"}
                />
              </div>
              {error ? <Alert>{error}</Alert> : null}
              <Button
                type="submit"
                size="lg"
                disabled={loading}
                className="!mt-6 w-full"
              >
                {loading
                  ? signup
                    ? "Creating account…"
                    : "Signing in…"
                  : signup
                    ? "Create account"
                    : "Sign in"}
                {loading ? null : (
                  <ArrowRightIcon size={16} weight="bold" aria-hidden />
                )}
              </Button>
              {canPasskey ? (
                <Button
                  variant="secondary"
                  size="lg"
                  disabled={loading}
                  onClick={passkey}
                  className="w-full"
                >
                  <FingerprintIcon size={16} aria-hidden />
                  Sign in with passkey
                </Button>
              ) : null}
            </form>
          </>
        )}
      </div>

      {signup || signupOpen ? (
        <p className="mt-6 text-center text-[13px] text-muted-foreground">
          {signup ? "Already have an account? " : "New here? "}
          <Link
            to={signup ? "/login" : "/signup"}
            search={
              signup && invite
                ? { next: `/invite?${new URLSearchParams({ invite })}` }
                : next
                  ? { next }
                  : {}
            }
            className="font-medium text-foreground transition hover:text-primary"
          >
            {signup ? "Sign in" : "Create an account"}
          </Link>
        </p>
      ) : null}
    </>
  );
}
