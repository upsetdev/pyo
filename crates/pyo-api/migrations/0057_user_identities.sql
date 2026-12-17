-- Signing in with Google or GitHub (social.rs): the provider's account
-- each Pyo account is linked to. One provider account opens one Pyo
-- account. A Pyo account can have both.
CREATE TABLE pyo.user_identities (
  -- 'google' or 'github'.
  provider   text NOT NULL CHECK (provider IN ('google', 'github')),
  -- The provider's id for the account: Google's `sub`, GitHub's user id.
  subject    text NOT NULL,
  user_id    text NOT NULL REFERENCES pyo.users (id) ON DELETE CASCADE,
  -- The verified email the provider gave when it was linked.
  email      text NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (provider, subject)
);
CREATE INDEX user_identities_user_idx ON pyo.user_identities (user_id);
