-- Sandbox servers without Tailscale (sandbox/relay.rs,
-- docs/cloud-sandbox-servers.md "Without Tailscale").

-- A sandbox server with no tailnet: its clients go through Pyo.
ALTER TABLE pyo.sandbox_servers ADD COLUMN relay boolean NOT NULL DEFAULT false;
-- Made by the Add sandbox server form as it opened, with an id the
-- dashboard chose. Until it joins or someone keeps it, leaving the form
-- takes it back, and a lost one is swept (sandbox/outbound `sweep_drafts`).
ALTER TABLE pyo.sandbox_servers ADD COLUMN draft boolean NOT NULL DEFAULT false;

-- A client call waiting for its server's socket (sandbox/relay.rs).
CREATE TABLE pyo.sandbox_relay_sessions (
  id         text PRIMARY KEY,           -- sbr_…
  server_id  text NOT NULL REFERENCES pyo.sandbox_servers (id) ON DELETE CASCADE,
  team_id    text,                       -- NULL: the installation's server
  relay      text,                       -- the replica holding the client (config.relay_addr)
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX sandbox_relay_sessions_server ON pyo.sandbox_relay_sessions (server_id);
CREATE INDEX sandbox_relay_sessions_created ON pyo.sandbox_relay_sessions (created_at);

-- Row security like the other team tables (0022, 0032, 0044). The
-- installation's servers' rows show to no team.
ALTER TABLE pyo.sandbox_relay_sessions ENABLE ROW LEVEL SECURITY;
CREATE POLICY team_rows ON pyo.sandbox_relay_sessions TO pyo_team
  USING (team_id = ANY (pyo.team_scope()))
  WITH CHECK (team_id = ANY (pyo.team_scope()));
